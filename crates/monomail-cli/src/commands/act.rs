//! Changing mail: archive, trash, junk, move, label, read, star, mute,
//! snooze, delete, undo, unsubscribe and rsvp. Each changes the store at
//! once, then waits for the server to take it.

use crate::cli::{LabelArgs, RsvpAnswer, RsvpArgs, UndoArgs};
use crate::ctx::{Ctx, Settled, Wait};
use crate::error::{CliError, Result};
use crate::output::{self, Mode, field, json_line};
use crate::resolve;
use crate::shapes::ActionOut;
use monomail_core::actions::{Action, Undo};
use monomail_core::calendar::Answer;
use monomail_core::model::{AccountId, MessageId};
use monomail_core::service::Mail;
use monomail_core::store::OutState;
use monomail_core::unsubscribe::How;
use std::collections::BTreeMap;

/// The accounts of these messages, checking each exists.
fn accounts_of(mail: &Mail, ids: &[MessageId]) -> Result<BTreeMap<AccountId, Vec<MessageId>>> {
    let mut by_account: BTreeMap<AccountId, Vec<MessageId>> = BTreeMap::new();
    for id in ids {
        let summary = mail.summary(*id).map_err(|_| {
            CliError::not_found(format!("There's no message {id}."))
                .hint("Find ids with `mm ls` or `mm search`.")
        })?;
        by_account.entry(summary.account).or_default().push(*id);
    }
    Ok(by_account)
}

fn describe(action: &Action, n: usize) -> String {
    let what = if action.whole_thread() {
        output::count(n, "conversation", "conversations")
    } else {
        output::count(n, "message", "messages")
    };
    format!("{} {what}", action.past())
}

/// Does `action` to `ids`, keeps its undo, waits for the server and says
/// what happened.
pub fn simple(ctx: &mut Ctx, name: &str, ids: &[String], action: Action) -> Result<()> {
    let ids = resolve::ids(ids)?;
    let mail = ctx.connect()?;
    let groups = accounts_of(&mail, &ids)?;
    let undo = mail.act(&ids, &action)?;
    let what = describe(&action, ids.len());
    finish(
        ctx,
        &mail,
        name,
        ids,
        what,
        undo,
        groups.into_keys().collect(),
    )
}

/// For `show --mark-read`: the change without a report.
pub fn apply_quietly(ctx: &mut Ctx, ids: &[MessageId], action: &Action) -> Result<()> {
    let mail = ctx.connect()?;
    let groups = accounts_of(&mail, ids)?;
    let undo = mail.act(ids, action)?;
    ctx.keep_undo(&describe(action, ids.len()), undo)?;
    let settled = ctx.settle(
        &mail,
        &Wait {
            accounts: groups.into_keys().collect(),
            doing: "Updating the server".into(),
            ..Wait::default()
        },
        None,
    )?;
    ctx.report_unsettled(&settled);
    Ok(())
}

fn finish(
    ctx: &mut Ctx,
    mail: &Mail,
    name: &str,
    ids: Vec<MessageId>,
    what: String,
    undo: Undo,
    accounts: Vec<AccountId>,
) -> Result<()> {
    let undo_id = ctx.keep_undo(&what, undo)?;
    let settled = ctx.settle(
        mail,
        &Wait {
            accounts,
            doing: "Updating the server".into(),
            ..Wait::default()
        },
        None,
    )?;
    print_result(ctx, name, ids, &what, undo_id, &settled);
    Ok(())
}

fn print_result(
    ctx: &Ctx,
    name: &str,
    ids: Vec<MessageId>,
    what: &str,
    undo_id: Option<String>,
    settled: &Settled,
) {
    match ctx.mode {
        Mode::Json => json_line(&ActionOut {
            action: name.to_string(),
            ids,
            message: what.to_string(),
            undo_id,
            synced: settled.synced,
            problem: settled.problem.clone(),
        }),
        Mode::Plain => println!("{}\t{}", undo_id.as_deref().unwrap_or("-"), field(what)),
        Mode::Human => {
            let undo = undo_id
                .map(|id| ctx.style.dim(&format!("  Undo: mm undo {id}")))
                .unwrap_or_default();
            println!("{} {what}.{undo}", ctx.style.green("✓"));
        }
    }
    ctx.report_unsettled(settled);
}

/// Splits `ids` by account and finds the mailbox `name` in each.
fn per_account(
    ctx: &mut Ctx,
    ids: &[String],
    name: &str,
    make: impl Fn(i64) -> Action,
) -> Result<(Vec<MessageId>, Undo, Vec<AccountId>, Action)> {
    let ids = resolve::ids(ids)?;
    let mail = ctx.connect()?;
    let groups = accounts_of(&mail, &ids)?;
    let mut undo = Undo::default();
    let mut last = None;
    // Find every mailbox before changing anything.
    let mut plans = Vec::new();
    for (account, messages) in &groups {
        let mailbox = resolve::mailbox(&mail, ctx, name, Some(account))?;
        plans.push((messages.clone(), make(mailbox.id)));
    }
    for (messages, action) in plans {
        undo.steps.extend(mail.act(&messages, &action)?.steps);
        last = Some(action);
    }
    let action = last.ok_or_else(|| CliError::usage("No message ids were given."))?;
    Ok((ids, undo, groups.into_keys().collect(), action))
}

pub fn move_to(ctx: &mut Ctx, ids: &[String], to: &str) -> Result<()> {
    let (ids, undo, accounts, action) =
        per_account(ctx, ids, to, |id| Action::Move { from: None, to: id })?;
    let what = format!("{} to {to}", describe(&action, ids.len()));
    let mail = ctx.mail()?;
    finish(ctx, &mail, "move", ids, what, undo, accounts)
}

pub fn label(ctx: &mut Ctx, args: &LabelArgs) -> Result<()> {
    let (name, add) = match (&args.add, &args.remove) {
        (Some(name), _) => (name.as_str(), true),
        (None, Some(name)) => (name.as_str(), false),
        (None, None) => return Err(CliError::usage("Say --add LABEL or --remove LABEL.")),
    };
    let (ids, undo, accounts, action) = per_account(ctx, &args.targets.ids, name, |id| {
        Action::Label { mailbox: id, add }
    })?;
    let what = format!("{} {name}", describe(&action, ids.len()));
    let mail = ctx.mail()?;
    finish(
        ctx,
        &mail,
        if add { "label" } else { "unlabel" },
        ids,
        what,
        undo,
        accounts,
    )
}

pub fn snooze(ctx: &mut Ctx, ids: &[String], until: &str) -> Result<()> {
    let at = crate::time::parse(until, ctx.now)
        .map_err(|e| CliError::usage(format!("{}{}.", e[..1].to_uppercase(), &e[1..])))?;
    let ids = resolve::ids(ids)?;
    let mail = ctx.connect()?;
    let groups = accounts_of(&mail, &ids)?;
    let action = Action::Snooze { until: Some(at) };
    let undo = mail.act(&ids, &action)?;
    let what = format!(
        "{} until {}",
        describe(&action, ids.len()),
        output::date(at, monomail_core::config::DateStyle::Absolute, ctx.now)
    );
    finish(
        ctx,
        &mail,
        "snooze",
        ids,
        what,
        undo,
        groups.into_keys().collect(),
    )
}

pub fn delete(ctx: &mut Ctx, ids: &[String], force: bool) -> Result<()> {
    let ids = resolve::ids(ids)?;
    let mail = ctx.mail()?;
    accounts_of(&mail, &ids)?;
    ctx.confirm(
        &format!(
            "Delete {} forever? This can't be undone.",
            output::count(ids.len(), "message", "messages")
        ),
        force,
    )?;
    simple(
        ctx,
        "delete",
        &ids.iter().map(i64::to_string).collect::<Vec<_>>(),
        Action::Delete,
    )
}

pub fn undo(ctx: &mut Ctx, args: UndoArgs) -> Result<()> {
    if args.list {
        let undos = ctx.undos();
        match ctx.mode {
            Mode::Json => {
                for kept in undos.iter().rev() {
                    json_line(&serde_json::json!({
                        "undo_id": kept.id,
                        "message": kept.what,
                        "at": output::iso(kept.at),
                    }));
                }
            }
            Mode::Plain => {
                for kept in undos.iter().rev() {
                    println!(
                        "{}\t{}\t{}",
                        kept.id,
                        output::iso(kept.at),
                        field(&kept.what)
                    );
                }
            }
            Mode::Human => {
                if undos.is_empty() {
                    println!("Nothing to undo.");
                }
                let rows: Vec<Vec<String>> = undos
                    .iter()
                    .rev()
                    .map(|k| {
                        vec![
                            ctx.style.bold(&k.id),
                            ctx.style.dim(&output::relative(k.at, ctx.now)),
                            k.what.clone(),
                        ]
                    })
                    .collect();
                if !rows.is_empty() {
                    print!(
                        "{}",
                        output::table(ctx.style, &["UNDO", "WHEN", "CHANGE"], &rows)
                    );
                }
            }
        }
        return Ok(());
    }
    let kept = ctx.take_undo(args.id.as_deref())?;
    let mail = ctx.connect()?;
    let mut accounts: Vec<AccountId> = kept
        .undo
        .steps
        .iter()
        .filter_map(|(id, _)| mail.summary(*id).ok().map(|s| s.account))
        .collect();
    accounts.sort();
    accounts.dedup();
    if let Err(e) = mail.undo(&kept.undo) {
        ctx.restore_undo(kept)?;
        return Err(e.into());
    }
    let settled = ctx.settle(
        &mail,
        &Wait {
            accounts,
            doing: "Updating the server".into(),
            ..Wait::default()
        },
        None,
    )?;
    let what = format!("Undid: {}", kept.what);
    match ctx.mode {
        Mode::Json => json_line(&serde_json::json!({
            "undone": kept.id,
            "message": kept.what,
            "synced": settled.synced,
        })),
        Mode::Plain => println!("{}\t{}", kept.id, field(&kept.what)),
        Mode::Human => println!("{} {what}.", ctx.style.green("✓")),
    }
    ctx.report_unsettled(&settled);
    Ok(())
}

/// Outbox entries of `account` due now: what rsvp and unsubscribe queued.
fn due_outbox(mail: &Mail, account: &AccountId, now: i64) -> Vec<i64> {
    mail.outbox()
        .unwrap_or_default()
        .into_iter()
        .filter(|o| &o.account == account && o.state == OutState::Waiting && o.send_at <= now + 1)
        .map(|o| o.id)
        .collect()
}

pub fn unsubscribe(ctx: &mut Ctx, id: &str) -> Result<()> {
    let id = resolve::id(id)?;
    let mail = ctx.connect_now("Unsubscribing")?;
    let account = mail.summary(id)?.account;
    let how = mail.unsubscribe(id)?;
    let (result, human, settled) = match &how {
        How::Done => (
            serde_json::json!({"result": "done"}),
            "Unsubscribed.".to_string(),
            None,
        ),
        How::Mail { to, .. } => {
            let outbox = due_outbox(&mail, &account, monomail_core::now());
            let settled = ctx.settle(
                &mail,
                &Wait {
                    outbox,
                    doing: "Sending the unsubscribe request".into(),
                    ..Wait::default()
                },
                None,
            )?;
            (
                serde_json::json!({"result": "mailed", "to": to.email, "synced": settled.synced}),
                format!(
                    "Asked to be unsubscribed by mail, to {}.",
                    output::clean(&to.email, false)
                ),
                Some(settled),
            )
        }
        How::Visit(url) => (
            serde_json::json!({"result": "visit", "url": url}),
            format!(
                "This list unsubscribes on a web page; open it to finish:\n  {}",
                output::clean(url, false)
            ),
            None,
        ),
    };
    match ctx.mode {
        Mode::Json => json_line(&result),
        Mode::Plain => println!("{}", result["result"].as_str().unwrap_or_default()),
        Mode::Human => println!("{} {human}", ctx.style.green("✓")),
    }
    if let Some(settled) = settled {
        ctx.report_unsettled(&settled);
    }
    Ok(())
}

pub fn rsvp(ctx: &mut Ctx, args: &RsvpArgs) -> Result<()> {
    let id = resolve::id(&args.id)?;
    let answer = match args.answer {
        RsvpAnswer::Accept => Answer::Accept,
        RsvpAnswer::Maybe => Answer::Tentative,
        RsvpAnswer::Decline => Answer::Decline,
    };
    let mail = ctx.connect()?;
    let account = mail.summary(id)?.account;
    mail.rsvp(id, answer)?;
    let outbox = due_outbox(&mail, &account, monomail_core::now());
    let settled = ctx.settle(
        &mail,
        &Wait {
            outbox,
            doing: "Sending your answer".into(),
            ..Wait::default()
        },
        None,
    )?;
    let word = match answer {
        Answer::Accept => "accept",
        Answer::Tentative => "maybe",
        Answer::Decline => "decline",
    };
    match ctx.mode {
        Mode::Json => json_line(&serde_json::json!({
            "id": id, "answer": word, "synced": settled.synced,
        })),
        Mode::Plain => println!("{word}"),
        Mode::Human => println!("{} {}.", ctx.style.green("✓"), answer.verb()),
    }
    ctx.report_unsettled(&settled);
    Ok(())
}
