//! What every command shares: the config, how to print, the mail (read
//! from this computer, or connected to the servers when a change has to
//! reach them), and the wait for the server to take what was queued.

use crate::cli::Global;
use crate::error::{CliError, Kind, Result};
use crate::output::{Mode, Style};
use crate::term::{self, CatchInterrupt, Spinner};
use monomail_core::accounts::Account;
use monomail_core::actions::Undo;
use monomail_core::config::{ColorChoice, Config, Format};
use monomail_core::model::AccountId;
use monomail_core::service::{Mail, Settings};
use monomail_core::store::{OutState, Store};
use monomail_core::sync::{Event, Listener, Options, Status};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Ctx {
    /// The support folder: the store, accounts and settings.
    pub dir: PathBuf,
    pub config: Config,
    pub mode: Mode,
    pub style: Style,
    /// Whether mm may prompt or open an editor.
    pub interactive: bool,
    /// Whether stderr may show a spinner or countdown.
    pub progress: bool,
    pub quiet: bool,
    pub offline: bool,
    pub timeout: Duration,
    /// `--account`, unresolved.
    pub account: Option<String>,
    pub now: i64,
    mail: Option<Rc<Mail>>,
    events: Option<Receiver<Event>>,
}

/// What a wait for the server came to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settled {
    /// The server has it.
    pub synced: bool,
    /// Why it hasn't, when it hasn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// It hasn't because an account is signed out.
    #[serde(skip)]
    pub auth: bool,
}

/// What to wait for.
#[derive(Default)]
pub struct Wait {
    /// Accounts whose queued changes must reach the server.
    pub accounts: Vec<AccountId>,
    /// Outbox entries that must go.
    pub outbox: Vec<i64>,
    /// What the spinner says: "Archiving".
    pub doing: String,
}

impl Ctx {
    pub fn new(global: &Global) -> Result<Ctx> {
        let dir = monomail_core::support_dir().ok_or_else(|| {
            CliError::usage("There's no home folder to keep mail in.")
                .hint("Set HOME, or MONOMAIL_SUPPORT_DIR to a folder.")
        })?;
        let config = Config::load()?;
        let stdout_tty = term::stdout_is_tty();
        let mode = if global.json {
            Mode::Json
        } else if global.plain {
            Mode::Plain
        } else {
            match config.cli.format {
                Format::Json => Mode::Json,
                Format::Plain => Mode::Plain,
                Format::Human => Mode::Human,
                Format::Auto if stdout_tty => Mode::Human,
                Format::Auto => Mode::Plain,
            }
        };
        let no_color_env = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let dumb = std::env::var("TERM").is_ok_and(|t| t == "dumb");
        let color = mode == Mode::Human
            && !global.no_color
            && match config.cli.color {
                ColorChoice::Always => true,
                ColorChoice::Never => false,
                ColorChoice::Auto => stdout_tty && !no_color_env && !dumb,
            };
        let interactive = !global.no_input && term::stdin_is_tty() && term::stderr_is_tty();
        let progress = !global.quiet && term::stderr_is_tty() && !dumb;
        Ok(Ctx {
            dir,
            timeout: Duration::from_secs(global.timeout.unwrap_or(config.cli.timeout).max(1)),
            config,
            mode,
            style: Style { color },
            interactive,
            progress,
            quiet: global.quiet,
            offline: global.offline,
            account: global.account.clone(),
            now: monomail_core::now(),
            mail: None,
            events: None,
        })
    }

    /// The mail as this computer has it, without connecting.
    pub fn mail(&mut self) -> Result<Rc<Mail>> {
        if let Some(mail) = &self.mail {
            return Ok(mail.clone());
        }
        std::fs::create_dir_all(&self.dir)?;
        let store = Store::open(&self.dir.join("mail.sqlite"))?;
        let mail = Rc::new(Mail::offline(&self.dir, store));
        self.mail = Some(mail.clone());
        Ok(mail)
    }

    /// Whether the mail is connected to the servers.
    pub fn live(&self) -> bool {
        self.events.is_some()
    }

    /// The mail, connected so that changes reach the servers; with
    /// `--offline`, the same as [`Ctx::mail`].
    pub fn connect(&mut self) -> Result<Rc<Mail>> {
        if self.offline || self.live() {
            return self.mail();
        }
        let (send, receive) = mpsc::channel();
        let send = Mutex::new(send);
        let listener: Listener = Arc::new(move |event| {
            if let Ok(send) = send.lock() {
                let _ = send.send(event);
            }
        });
        let mail = Mail::open(
            &self.dir,
            Options {
                watch: false,
                every: None,
            },
            listener,
        )?;
        let mail = Rc::new(mail);
        self.mail = Some(mail.clone());
        self.events = Some(receive);
        Ok(mail)
    }

    /// Like [`Ctx::connect`], but refuses `--offline`: for what can't be
    /// queued, such as signing in.
    pub fn connect_now(&mut self, what: &str) -> Result<Rc<Mail>> {
        if self.offline {
            return Err(CliError::usage(format!("{what} needs the server."))
                .hint("Run it again without --offline."));
        }
        self.connect()
    }

    /// The settings, with config.lua's `mail` keys over the saved ones.
    pub fn settings(&self, mail: &Mail) -> Settings {
        self.config.mail.apply(mail.settings())
    }

    /// Waits for the server to take what `wait` names, showing a spinner.
    /// Ctrl-C, while `interrupt` catches it, ends the wait as Interrupted.
    pub fn settle(
        &self,
        mail: &Mail,
        wait: &Wait,
        interrupt: Option<&CatchInterrupt>,
    ) -> Result<Settled> {
        let Some(events) = &self.events else {
            return Ok(Settled {
                synced: false,
                problem: Some("offline".into()),
                auth: false,
            });
        };
        let deadline = Instant::now() + self.timeout;
        let mut spinner = Spinner::new(self.progress);
        let watched: HashSet<&AccountId> = wait.accounts.iter().collect();
        let mut problem: Option<String> = None;
        loop {
            let (queued, failed) = {
                let store = mail.store();
                let mut queued = 0;
                for account in &wait.accounts {
                    queued += store.pending(account).map(|p| p.len()).unwrap_or(0);
                }
                let mut failed = None;
                for id in &wait.outbox {
                    if let Ok(out) = store.outgoing(*id) {
                        match out.state {
                            OutState::Failed => {
                                failed = Some((
                                    *id,
                                    out.error.unwrap_or_else(|| "the server refused it".into()),
                                ))
                            }
                            _ => queued += 1,
                        }
                    }
                }
                (queued, failed)
            };
            if let Some((id, error)) = failed {
                spinner.clear();
                return Err(CliError::failed(format!("Couldn't send it: {error}"))
                    .hint(format!("It's kept in the outbox: `mm outbox retry {id}` tries again, `mm outbox cancel {id}` takes it back.")));
            }
            if queued == 0 {
                return Ok(Settled {
                    synced: true,
                    problem: None,
                    auth: false,
                });
            }
            if interrupt.is_some_and(CatchInterrupt::interrupted) {
                spinner.clear();
                return Err(CliError::new(Kind::Interrupted, "Interrupted."));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(Settled {
                    synced: false,
                    problem: Some(
                        problem.unwrap_or_else(|| "the server didn't answer in time".into()),
                    ),
                    auth: false,
                });
            }
            let note = problem
                .as_deref()
                .map(|p| format!(" ({p}; retrying)"))
                .unwrap_or_default();
            spinner.tick(&format!("{}…{note}", wait.doing));
            match events.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(Event::Status { account, status }) if watched.contains(&account) => match status
                {
                    // Retrying won't help until the user signs in again.
                    Status::SignedOut(message) => {
                        spinner.clear();
                        return Ok(Settled {
                            synced: false,
                            problem: Some(format!(
                                "{account} is signed out: {}; sign in again in Monomail's Settings",
                                message.trim_end_matches('.')
                            )),
                            auth: true,
                        });
                    }
                    Status::Offline(message) => problem = Some(message),
                    _ => {}
                },
                Ok(Event::Dropped { account, error }) if watched.contains(&account) => {
                    spinner.clear();
                    self.warn(&format!(
                        "The server refused a change on {account}: {error}"
                    ));
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Ok(Settled {
                        synced: false,
                        problem: Some("sync stopped".into()),
                        auth: false,
                    });
                }
            }
        }
    }

    /// The next event from the servers, for `mm sync`.
    pub fn event(&self, wait: Duration) -> Option<Event> {
        self.events.as_ref()?.recv_timeout(wait).ok()
    }

    /// Tells a person what happened, on stderr; quiet in `--quiet` and
    /// `--json`, where stdout says it.
    pub fn say(&self, text: &str) {
        if !self.quiet && self.mode != Mode::Json {
            eprintln!("{text}");
        }
    }

    /// A problem that didn't stop the command.
    pub fn warn(&self, text: &str) {
        if !self.quiet {
            let style = Style {
                color: self.style.color && term::stderr_is_tty(),
            };
            eprintln!("{} {text}", style.yellow("warning:"));
        }
    }

    /// Says that a change hasn't reached the server, and that it will.
    pub fn report_unsettled(&self, settled: &Settled) {
        if settled.synced {
            return;
        }
        if self.offline {
            self.say(
                "Queued here; it reaches the server the next time Monomail or `mm sync` runs.",
            );
        } else {
            self.warn(&format!(
                "Done here, but the server hasn't confirmed yet ({}). It stays queued and goes the next time Monomail or `mm sync` runs.",
                settled.problem.as_deref().unwrap_or("no answer")
            ));
        }
    }

    /// Asks before something that can't be undone. Without a terminal to
    /// ask in, `force` must say yes.
    pub fn confirm(&self, question: &str, force: bool) -> Result<()> {
        if force {
            return Ok(());
        }
        if !self.interactive {
            return Err(
                CliError::new(Kind::Declined, format!("{question} Not without --force."))
                    .hint("Run it again with --force to go ahead without being asked."),
            );
        }
        if term::confirm(question) {
            Ok(())
        } else {
            Err(CliError::new(Kind::Declined, "Nothing changed."))
        }
    }

    /// The account `name` means: an id, address, label or config alias.
    pub fn find_account(&self, mail: &Mail, name: &str) -> Result<Account> {
        let accounts = mail.accounts();
        let target = self
            .config
            .aliases
            .iter()
            .find(|(alias, _)| alias.eq_ignore_ascii_case(name))
            .map_or(name, |(_, target)| target.as_str());
        let matches = |a: &Account| {
            a.id.0 == target
                || a.email.eq_ignore_ascii_case(target)
                || a.label.eq_ignore_ascii_case(target)
                || a.aliases
                    .iter()
                    .any(|x| x.email.eq_ignore_ascii_case(target))
        };
        let found: Vec<&Account> = accounts.iter().filter(|a| matches(a)).collect();
        match found.as_slice() {
            [one] => Ok((*one).clone()),
            [] => Err(
                CliError::not_found(format!("There's no account \"{name}\".")).hint(
                    if accounts.is_empty() {
                        "Add one with `mm accounts add you@example.com`.".to_string()
                    } else {
                        format!(
                            "Accounts: {}. See `mm accounts`.",
                            accounts
                                .iter()
                                .map(|a| a.id.0.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    },
                ),
            ),
            many => Err(CliError::usage(format!(
                "\"{name}\" could be {}.",
                many.iter()
                    .map(|a| a.id.0.as_str())
                    .collect::<Vec<_>>()
                    .join(" or ")
            ))
            .hint("Use the account's id.")),
        }
    }

    /// `--account`, resolved.
    pub fn chosen_account(&self, mail: &Mail) -> Result<Option<Account>> {
        match &self.account {
            Some(name) => self.find_account(mail, name).map(Some),
            None => Ok(None),
        }
    }

    // Undo history: the last changes mm made, kept between runs.

    fn undo_path(&self) -> PathBuf {
        self.dir.join("cli-undo.json")
    }

    fn undo_history(&self) -> History {
        std::fs::read(self.undo_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_undo_history(&self, history: &History) -> Result<()> {
        let bytes =
            serde_json::to_vec_pretty(history).map_err(|e| CliError::failed(e.to_string()))?;
        std::fs::create_dir_all(&self.dir)?;
        monomail_core::write_atomically(&self.undo_path(), &bytes)?;
        Ok(())
    }

    /// Keeps an undo and returns its id, or none when there's nothing to undo.
    pub fn keep_undo(&self, what: &str, undo: Undo) -> Result<Option<String>> {
        if undo.is_empty() {
            return Ok(None);
        }
        let mut history = self.undo_history();
        history.next = history.next.max(1);
        let id = format!("u{}", history.next);
        history.next += 1;
        history.undos.push(Kept {
            id: id.clone(),
            what: what.to_string(),
            at: self.now,
            undo,
        });
        let excess = history.undos.len().saturating_sub(UNDOS_KEPT);
        history.undos.drain(..excess);
        self.save_undo_history(&history)?;
        Ok(Some(id))
    }

    /// The undos kept, newest last.
    pub fn undos(&self) -> Vec<Kept> {
        self.undo_history().undos
    }

    /// Takes an undo out of the history: `id`'s, or the newest.
    pub fn take_undo(&self, id: Option<&str>) -> Result<Kept> {
        let mut history = self.undo_history();
        let at = match id {
            Some(id) => {
                let id = if id.starts_with('u') {
                    id.to_string()
                } else {
                    format!("u{id}")
                };
                history
                    .undos
                    .iter()
                    .position(|k| k.id == id)
                    .ok_or_else(|| {
                        CliError::not_found(format!("There's no undo {id}: it was used, or is older than the last {UNDOS_KEPT}."))
                            .hint("See what's left with `mm undo --list`.")
                    })?
            }
            None => history
                .undos
                .len()
                .checked_sub(1)
                .ok_or_else(|| CliError::not_found("There's nothing to undo."))?,
        };
        let kept = history.undos.remove(at);
        self.save_undo_history(&history)?;
        Ok(kept)
    }

    /// Puts an undo back after it failed.
    pub fn restore_undo(&self, kept: Kept) -> Result<()> {
        let mut history = self.undo_history();
        history.undos.push(kept);
        self.save_undo_history(&history)
    }
}

const UNDOS_KEPT: usize = 20;

#[derive(Default, Serialize, Deserialize)]
struct History {
    next: u64,
    undos: Vec<Kept>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Kept {
    pub id: String,
    /// As the change said it: "Archived 2 conversations".
    pub what: String,
    pub at: i64,
    pub undo: Undo,
}
