//! Keeps each account in step with its server, on threads of its own: one
//! worker that flushes queued changes, sends what's due and syncs, and one
//! watcher that holds an IDLE or push connection and wakes the worker.

use crate::accounts::{Account, Accounts};
use crate::actions::{self, Action};
use crate::backend::{self, Backend, Filed};
use crate::compose::{Draft, Kind};
use crate::model::{AccountId, MessageId, Role};
use crate::rules::{self, Rules};
use crate::secrets::Secrets;
use crate::store::{FlagChange, Op, OutState, Store};
use crate::{Error, ErrorCode, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Syncing,
    Idle,
    /// Can't reach the server; it tries again.
    Offline(String),
    /// The server refused the password or token.
    SignedOut(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Status {
        account: AccountId,
        status: Status,
    },
    /// The store changed: lists should read it again.
    Changed {
        account: Option<AccountId>,
    },
    /// New mail that stayed in the inbox, for notifications.
    Arrived {
        account: AccountId,
        messages: Vec<MessageId>,
    },
    Sent {
        account: AccountId,
        subject: String,
    },
    SendFailed {
        account: AccountId,
        subject: String,
        error: String,
    },
    /// A queued change the server kept refusing, given up on.
    Dropped {
        account: AccountId,
        error: String,
    },
}

pub type Listener = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct Options {
    /// Hold an IDLE or push connection for each account.
    pub watch: bool,
    /// How often to sync without being asked; none syncs only when asked.
    pub every: Option<Duration>,
}

enum Command {
    Sync,
    /// Flush queued changes and the outbox now.
    Flush,
    Fetch(MessageId, Sender<Result<()>>),
    Stop,
}

struct Worker {
    commands: Sender<Command>,
    stop: Arc<AtomicBool>,
}

pub struct Engine {
    db: PathBuf,
    accounts: Accounts,
    secrets: Secrets,
    rules: Rules,
    options: Options,
    listener: Listener,
    workers: Mutex<HashMap<AccountId, Worker>>,
    stop: Arc<AtomicBool>,
}

/// How many times a queued change is tried before it's dropped.
const ATTEMPTS: u32 = 5;
const MAX_BACKOFF: Duration = Duration::from_secs(300);

impl Engine {
    pub fn start(
        db: PathBuf,
        accounts: Accounts,
        secrets: Secrets,
        rules: Rules,
        options: Options,
        listener: Listener,
    ) -> Arc<Engine> {
        let engine = Arc::new(Engine {
            db,
            accounts,
            secrets,
            rules,
            options,
            listener,
            workers: Mutex::new(HashMap::new()),
            stop: Arc::new(AtomicBool::new(false)),
        });
        engine.refresh();
        if engine.options.every.is_some() {
            engine.start_clock();
        }
        engine
    }

    /// Starts workers for new accounts and stops those of removed ones.
    pub fn refresh(&self) {
        let accounts = self.accounts.list();
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        workers.retain(|id, worker| {
            let keep = accounts.iter().any(|a| &a.id == id);
            if !keep {
                worker.stop.store(true, Ordering::Relaxed);
                let _ = worker.commands.send(Command::Stop);
            }
            keep
        });
        for account in accounts {
            if workers.contains_key(&account.id) {
                continue;
            }
            let (send, receive) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let context = Context {
                db: self.db.clone(),
                account: account.id.clone(),
                accounts: self.accounts.clone(),
                secrets: self.secrets.clone(),
                rules: self.rules.clone(),
                listener: self.listener.clone(),
                every: self.options.every,
                stop: stop.clone(),
            };
            if self.options.watch {
                let (wake, context) = (send.clone(), context.clone());
                std::thread::Builder::new()
                    .name(format!("watch {}", account.id))
                    .spawn(move || watch(context, wake))
                    .ok();
            }
            std::thread::Builder::new()
                .name(format!("sync {}", account.id))
                .spawn(move || work(context, receive))
                .ok();
            workers.insert(
                account.id,
                Worker {
                    commands: send,
                    stop,
                },
            );
        }
    }

    fn send(&self, account: Option<&AccountId>, command: impl Fn() -> Command) {
        let workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, worker) in workers.iter() {
            if account.is_none_or(|a| a == id) {
                let _ = worker.commands.send(command());
            }
        }
    }

    pub fn sync(&self, account: Option<&AccountId>) {
        self.send(account, || Command::Sync);
    }

    /// Sends queued changes and mail now.
    pub fn flush(&self, account: Option<&AccountId>) {
        self.send(account, || Command::Flush);
    }

    /// Fetches a message's body, waiting up to a minute.
    pub fn fetch(&self, account: &AccountId, message: MessageId) -> Result<()> {
        let (reply, answer) = mpsc::channel();
        {
            let workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
            let worker = workers
                .get(account)
                .ok_or_else(|| Error::not_found(format!("No account {account}.")))?;
            worker
                .commands
                .send(Command::Fetch(message, reply))
                .map_err(|_| Error::new(ErrorCode::Network, "The account's sync stopped."))?;
        }
        answer.recv_timeout(Duration::from_secs(60)).map_err(|_| {
            Error::new(
                ErrorCode::Network,
                "The server took too long to send the message.",
            )
        })?
    }

    /// Wakes snoozed mail and sends what's due, every half minute.
    fn start_clock(self: &Arc<Self>) {
        let engine = Arc::downgrade(self);
        let stop = self.stop.clone();
        std::thread::Builder::new()
            .name("mail clock".into())
            .spawn(move || {
                let mut last = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    let (tick, ticked) = mpsc::channel::<()>();
                    let _ = ticked.recv_timeout(Duration::from_secs(30));
                    drop(tick);
                    let Some(engine) = engine.upgrade() else {
                        return;
                    };
                    if let Ok(store) = Store::open(&engine.db)
                        && let Ok(woke) = store.wake_snoozed(crate::now())
                        && !woke.is_empty()
                    {
                        (engine.listener)(Event::Changed { account: None });
                    }
                    // After a sleep, catch up at once.
                    if last.elapsed() > Duration::from_secs(120) {
                        engine.sync(None);
                    }
                    last = Instant::now();
                    engine.flush(None);
                }
            })
            .ok();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for worker in self
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            worker.stop.store(true, Ordering::Relaxed);
            let _ = worker.commands.send(Command::Stop);
        }
    }
}

#[derive(Clone)]
struct Context {
    db: PathBuf,
    account: AccountId,
    accounts: Accounts,
    secrets: Secrets,
    rules: Rules,
    listener: Listener,
    every: Option<Duration>,
    stop: Arc<AtomicBool>,
}

impl Context {
    fn say(&self, event: Event) {
        (self.listener)(event);
    }

    fn status(&self, status: Status) {
        self.say(Event::Status {
            account: self.account.clone(),
            status,
        });
    }

    fn account(&self) -> Option<Account> {
        self.accounts.get(&self.account)
    }

    fn connect(&self) -> Result<Box<dyn Backend>> {
        let account = self
            .account()
            .ok_or_else(|| Error::not_found("The account was removed."))?;
        backend::connect(&account, &self.secrets)
    }

    fn offline(&self, e: &Error) {
        self.status(if e.code == ErrorCode::Auth {
            Status::SignedOut(e.message.clone())
        } else {
            Status::Offline(e.message.clone())
        });
    }
}

/// Whether an error means the connection is gone, rather than one request
/// failing.
fn lost(e: &Error) -> bool {
    matches!(e.code, ErrorCode::Network | ErrorCode::Auth)
}

fn work(context: Context, commands: mpsc::Receiver<Command>) {
    let store = match Store::open(&context.db) {
        Ok(store) => store,
        Err(e) => return context.offline(&e),
    };
    let mut backend: Option<Box<dyn Backend>> = None;
    let mut backoff = Duration::from_secs(5);
    let mut sync_due = true;
    let mut last_sync = Instant::now();
    while !context.stop.load(Ordering::Relaxed) {
        if backend.is_none() {
            context.status(Status::Connecting);
            match context.connect() {
                Ok(connected) => {
                    backend = Some(connected);
                    backoff = Duration::from_secs(5);
                }
                Err(e) => {
                    context.offline(&e);
                    match commands.recv_timeout(backoff) {
                        Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(Command::Fetch(_, reply)) => {
                            let _ = reply.send(Err(e));
                        }
                        _ => {}
                    }
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            }
        }
        let Some(server) = backend.as_mut() else {
            continue;
        };
        let mut result = flush(&context, &store, server.as_mut())
            .and_then(|_| send_due(&context, &store, server.as_mut()));
        if result.is_ok() && sync_due {
            context.status(Status::Syncing);
            let account = context.account.clone();
            let mut progress = || {
                context.say(Event::Changed {
                    account: Some(account.clone()),
                })
            };
            result = server.sync(&store, &mut progress).map(|report| {
                arrived(&context, &store, report.new);
                context.say(Event::Changed {
                    account: Some(context.account.clone()),
                });
            });
            if result.is_ok() {
                sync_due = false;
                last_sync = Instant::now();
                // Bodies for the rest, a few at a time between commands.
                if let Ok(missing) = store.incomplete(&context.account, 20) {
                    for id in missing {
                        if server.fetch(&store, id).is_err() {
                            break;
                        }
                    }
                }
            }
        }
        if let Err(e) = result {
            if lost(&e) {
                context.offline(&e);
                backend = None;
                continue;
            }
            eprintln!("monomail: {}: {}", context.account, e.message);
        }
        context.status(Status::Idle);
        let wait = next_wait(&store, &context, last_sync);
        match commands.recv_timeout(wait) {
            Ok(Command::Sync) => sync_due = true,
            Ok(Command::Flush) => {}
            Ok(Command::Fetch(id, reply)) => {
                let fetched = server_fetch(&mut backend, &store, id);
                let _ = reply.send(fetched);
            }
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                sync_due = context
                    .every
                    .is_some_and(|every| last_sync.elapsed() >= every);
            }
        }
    }
}

fn server_fetch(
    backend: &mut Option<Box<dyn Backend>>,
    store: &Store,
    id: MessageId,
) -> Result<()> {
    let server = backend
        .as_mut()
        .ok_or_else(|| Error::new(ErrorCode::Network, "Not connected."))?;
    let fetched = server.fetch(store, id);
    if fetched.as_ref().is_err_and(lost) {
        *backend = None;
    }
    fetched
}

/// Until the next periodic sync, or the next message due to go out.
fn next_wait(store: &Store, context: &Context, last_sync: Instant) -> Duration {
    let mut wait = context.every.map_or(Duration::from_secs(3600), |every| {
        every.saturating_sub(last_sync.elapsed())
    });
    if let Ok(outbox) = store.outbox() {
        let now = crate::now();
        for out in outbox
            .iter()
            .filter(|o| o.account == context.account && o.state == OutState::Waiting)
        {
            wait = wait.min(Duration::from_secs(
                out.send_at.saturating_sub(now).max(0) as u64
            ));
        }
    }
    wait.max(Duration::from_millis(200))
}

/// Makes the queued changes on the server, in order.
fn flush(context: &Context, store: &Store, server: &mut dyn Backend) -> Result<()> {
    for pending in store.pending(&context.account)? {
        match server.apply(store, &pending.op) {
            Ok(()) => store.done(pending.id)?,
            Err(e) if lost(&e) => return Err(e),
            // The message is already gone: nothing left to do.
            Err(e) if e.code == ErrorCode::NotFound => store.done(pending.id)?,
            Err(e) if pending.attempts + 1 >= ATTEMPTS => {
                store.done(pending.id)?;
                context.say(Event::Dropped {
                    account: context.account.clone(),
                    error: e.message,
                });
                // What the store shows may now be wrong: read the server's.
                server.sync(store, &mut || {})?;
                context.say(Event::Changed {
                    account: Some(context.account.clone()),
                });
            }
            Err(e) => {
                store.failed(pending.id, &e.message)?;
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Sends what's due from this account's outbox.
fn send_due(context: &Context, store: &Store, server: &mut dyn Backend) -> Result<()> {
    let now = crate::now();
    for out in store.outbox()? {
        if out.account != context.account || out.state != OutState::Waiting || out.send_at > now {
            continue;
        }
        if !store.claim_send(out.id)? {
            continue;
        }
        match server.send(store, &out.raw, &out.envelope) {
            Ok(filed) => {
                if filed == Filed::No
                    && let Some(sent) = store.mailbox_with_role(&context.account, Role::Sent)?
                    && let Err(e) = server.apply(
                        store,
                        &Op::Append {
                            mailbox: sent.id,
                            raw_from_outbox: Some(out.id),
                            draft: None,
                        },
                    )
                {
                    eprintln!("monomail: couldn't file a copy in Sent: {}", e.message);
                }
                let kind = out
                    .draft
                    .and_then(|d| store.draft(d).ok())
                    .and_then(|(_, body)| serde_json::from_str::<Draft>(&body).ok())
                    .map(|d| d.kind);
                if let Some(original) = out
                    .reply_to_message
                    .filter(|&m| store.summary_of(m).is_ok())
                {
                    let set = if kind == Some(Kind::Forward) {
                        FlagChange {
                            forwarded: Some(true),
                            ..FlagChange::default()
                        }
                    } else {
                        FlagChange {
                            answered: Some(true),
                            ..FlagChange::default()
                        }
                    };
                    store.change_flags(original, set)?;
                    store.enqueue(
                        &context.account,
                        &Op::Flags {
                            message: original,
                            set,
                        },
                    )?;
                }
                for to in &out.envelope.to {
                    store.learn(&crate::model::Address::new(None, to), now, true)?;
                }
                if let Some(draft) = out.draft {
                    store.discard_draft(draft)?;
                }
                store.sent(out.id)?;
                context.say(Event::Sent {
                    account: context.account.clone(),
                    subject: out.subject,
                });
            }
            Err(e) => {
                store.set_send_state(out.id, OutState::Failed, Some(&e.message))?;
                context.say(Event::SendFailed {
                    account: context.account.clone(),
                    subject: out.subject,
                    error: e.message.clone(),
                });
                if lost(&e) {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

/// Runs the rules and mutes over new mail, and tells of what stayed.
fn arrived(context: &Context, store: &Store, new: Vec<MessageId>) {
    if new.is_empty() {
        return;
    }
    let accounts = context.accounts.list();
    let rules = context.rules.list();
    let mut stayed = Vec::new();
    for id in new {
        let mut acted = Vec::new();
        if store
            .thread_of(id)
            .and_then(|t| store.is_muted(t))
            .unwrap_or(false)
        {
            acted.push(Action::Archive);
        }
        acted.extend(rules::actions(store, &rules, id).unwrap_or_default());
        for action in &acted {
            if let Err(e) = actions::apply_all(store, &accounts, &[id], action) {
                eprintln!("monomail: a rule couldn't run: {}", e.message);
            }
        }
        let still_in_inbox = store.memberships(id).ok().is_some_and(|boxes| {
            boxes
                .iter()
                .any(|(b, _)| store.mailbox(*b).is_ok_and(|m| m.role == Role::Inbox))
        });
        if still_in_inbox && !store.flags(id).map(|f| f.seen).unwrap_or(true) {
            stayed.push(id);
        }
    }
    if !stayed.is_empty() {
        context.say(Event::Arrived {
            account: context.account.clone(),
            messages: stayed,
        });
    }
}

/// Holds the server's change notifications open and wakes the worker.
fn watch(context: Context, wake: Sender<Command>) {
    let mut backoff = Duration::from_secs(10);
    let mut connection: Option<Box<dyn Backend>> = None;
    while !context.stop.load(Ordering::Relaxed) {
        let server = match connection.as_mut() {
            Some(server) => server,
            None => match context.connect() {
                Ok(server) => {
                    backoff = Duration::from_secs(10);
                    connection.insert(server)
                }
                Err(_) => {
                    let (pause, paused) = mpsc::channel::<()>();
                    let _ = paused.recv_timeout(backoff);
                    drop(pause);
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            },
        };
        match server.wait(Duration::from_secs(25 * 60)) {
            Ok(true) => {
                if wake.send(Command::Sync).is_err() {
                    return;
                }
            }
            Ok(false) => {}
            Err(_) => connection = None,
        }
    }
}
