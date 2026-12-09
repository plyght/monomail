//! `mm sync`: connects every account (or `--account`'s), sends what's
//! queued and fetches new mail, then says how each went.

use crate::ctx::Ctx;
use crate::error::{CliError, Kind, Result};
use crate::output::{Mode, clean, json_line};
use crate::term::Spinner;
use monomail_core::model::AccountId;
use monomail_core::sync::{Event, Status};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq)]
enum State {
    Waiting,
    Syncing,
    Done,
    Failed { auth: bool, error: String },
}

/// A first sync of a big mailbox takes a while; mm waits at least this.
const LEAST: Duration = Duration::from_secs(300);

pub fn run(ctx: &mut Ctx) -> Result<()> {
    let mail = ctx.connect_now("Syncing")?;
    let accounts: Vec<AccountId> = match ctx.chosen_account(&mail)? {
        Some(account) => vec![account.id],
        None => mail.accounts().into_iter().map(|a| a.id).collect(),
    };
    if accounts.is_empty() {
        return Err(CliError::usage("There are no accounts to sync.")
            .hint("Add one with `mm accounts add you@example.com`."));
    }
    let mut states: BTreeMap<AccountId, State> = accounts
        .iter()
        .map(|a| (a.clone(), State::Waiting))
        .collect();
    let deadline = Instant::now() + ctx.timeout.max(LEAST);
    let mut spinner = Spinner::new(ctx.progress);
    while states
        .values()
        .any(|s| matches!(s, State::Waiting | State::Syncing))
        && Instant::now() < deadline
    {
        let busy: Vec<&str> = states
            .iter()
            .filter(|(_, s)| matches!(s, State::Waiting | State::Syncing))
            .map(|(a, _)| a.0.as_str())
            .collect();
        spinner.tick(&format!("Syncing {}…", busy.join(", ")));
        if let Some(Event::Status { account, status }) = ctx.event(Duration::from_millis(100))
            && let Some(state) = states.get_mut(&account)
            && matches!(state, State::Waiting | State::Syncing)
        {
            match status {
                Status::Syncing => *state = State::Syncing,
                Status::Idle => *state = State::Done,
                Status::Offline(error) => *state = State::Failed { auth: false, error },
                Status::SignedOut(error) => *state = State::Failed { auth: true, error },
                Status::Connecting => {}
            }
        }
    }
    spinner.clear();
    for state in states.values_mut() {
        if matches!(state, State::Waiting | State::Syncing) {
            *state = State::Failed {
                auth: false,
                error: "still syncing when time ran out; run it again to carry on".into(),
            };
        }
    }
    let unread = mail.unread().unwrap_or(0);
    match ctx.mode {
        Mode::Json => {
            let list: Vec<_> = states
                .iter()
                .map(|(account, state)| {
                    let error = match state {
                        State::Failed { error, .. } => Some(error.clone()),
                        _ => None,
                    };
                    serde_json::json!({
                        "account": account,
                        "synced": error.is_none(),
                        "error": error,
                    })
                })
                .collect();
            json_line(&serde_json::json!({ "accounts": list, "unread_inbox": unread }));
        }
        Mode::Plain => {
            for (account, state) in &states {
                match state {
                    State::Failed { error, .. } => {
                        println!("{account}\tfailed\t{}", clean(error, false))
                    }
                    _ => println!("{account}\tsynced\t"),
                }
            }
        }
        Mode::Human => {
            for (account, state) in &states {
                match state {
                    State::Failed { error, .. } => println!(
                        "{} {}  {}",
                        ctx.style.red("✗"),
                        ctx.style.bold(&account.0),
                        clean(error, false)
                    ),
                    _ => println!(
                        "{} {}  synced",
                        ctx.style.green("✓"),
                        ctx.style.bold(&account.0)
                    ),
                }
            }
            println!(
                "{}",
                ctx.style.dim(&format!("{unread} unread in the inbox."))
            );
        }
    }
    let failed: Vec<&State> = states
        .values()
        .filter(|s| matches!(s, State::Failed { .. }))
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    let auth = failed
        .iter()
        .all(|s| matches!(s, State::Failed { auth: true, .. }));
    Err(CliError::new(
        if auth { Kind::Auth } else { Kind::Unreachable },
        format!("{} of {} accounts didn't sync.", failed.len(), states.len()),
    ))
}
