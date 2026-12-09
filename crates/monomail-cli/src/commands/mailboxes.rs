//! `mm mailboxes`: list, create, rename, delete.

use crate::cli::MailboxesCommand;
use crate::ctx::{Ctx, Wait};
use crate::error::{CliError, Result};
use crate::output::{self, Mode, field, json_line};
use crate::resolve;
use crate::shapes::MailboxOut;
use monomail_core::model::Role;
use serde_json::json;

pub fn run(ctx: &mut Ctx, command: Option<MailboxesCommand>) -> Result<()> {
    match command.unwrap_or(MailboxesCommand::List) {
        MailboxesCommand::List => list(ctx),
        MailboxesCommand::Create { name } => create(ctx, &name),
        MailboxesCommand::Rename { mailbox, name } => rename(ctx, &mailbox, &name),
        MailboxesCommand::Delete { mailbox, force } => delete(ctx, &mailbox, force),
    }
}

fn list(ctx: &mut Ctx) -> Result<()> {
    let mail = ctx.mail()?;
    let account = ctx.chosen_account(&mail)?;
    let order: Vec<_> = mail.accounts().into_iter().map(|a| a.id).collect();
    let mut boxes = mail.mailboxes(account.as_ref().map(|a| &a.id))?;
    boxes.sort_by(|a, b| {
        let rank = |id| order.iter().position(|o| o == id).unwrap_or(usize::MAX);
        rank(&a.account)
            .cmp(&rank(&b.account))
            .then(a.role.rank().cmp(&b.role.rank()))
            .then(a.path.to_lowercase().cmp(&b.path.to_lowercase()))
    });
    match ctx.mode {
        Mode::Json => {
            for b in &boxes {
                json_line(&MailboxOut::of(b));
            }
        }
        Mode::Plain => {
            for b in &boxes {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    b.id,
                    field(&b.account.0),
                    field(&b.path),
                    role_word(b.role),
                    b.unread,
                    b.total
                );
            }
        }
        Mode::Human => {
            if boxes.is_empty() {
                println!("No mailboxes yet.");
                println!("{}", ctx.style.dim("Fetch them with `mm sync`."));
                return Ok(());
            }
            let rows: Vec<Vec<String>> = boxes
                .iter()
                .map(|b| {
                    let depth = if b.role == Role::Custom {
                        b.path.matches('/').count()
                    } else {
                        0
                    };
                    let name = format!("{}{}", "  ".repeat(depth), output::clean(b.title(), false));
                    let unread = if b.unread > 0 {
                        ctx.style.bold(&b.unread.to_string())
                    } else {
                        ctx.style.dim("0")
                    };
                    vec![
                        ctx.style.dim(&b.account.0),
                        if b.unread > 0 {
                            ctx.style.bold(&name)
                        } else {
                            name
                        },
                        unread,
                        ctx.style.dim(&b.total.to_string()),
                        ctx.style.dim(&b.id.to_string()),
                    ]
                })
                .collect();
            print!(
                "{}",
                output::table(
                    ctx.style,
                    &["ACCOUNT", "MAILBOX", "UNREAD", "TOTAL", "ID"],
                    &rows
                )
            );
        }
    }
    Ok(())
}

fn role_word(role: Role) -> String {
    serde_json::to_value(role)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn finish(ctx: &Ctx, settled: &crate::ctx::Settled, json: serde_json::Value, human: String) {
    match ctx.mode {
        Mode::Json => {
            let mut json = json;
            json["synced"] = settled.synced.into();
            json_line(&json);
        }
        Mode::Plain | Mode::Human => println!("{human}"),
    }
    ctx.report_unsettled(settled);
}

fn create(ctx: &mut Ctx, name: &str) -> Result<()> {
    let mail = ctx.connect()?;
    let account = match ctx.chosen_account(&mail)? {
        Some(account) => account,
        None => match mail.accounts().as_slice() {
            [only] => only.clone(),
            [] => return Err(CliError::usage("Add an account first: `mm accounts add`.")),
            _ => {
                return Err(
                    CliError::usage("Which account should it be in?").hint("Say with --account.")
                );
            }
        },
    };
    mail.create_mailbox(&account.id, name)?;
    let settled = ctx.settle(
        &mail,
        &Wait {
            accounts: vec![account.id.clone()],
            doing: format!("Creating {name}"),
            ..Wait::default()
        },
        None,
    )?;
    finish(
        ctx,
        &settled,
        json!({"created": name.trim(), "account": account.id}),
        format!(
            "{} Created {} in {}.",
            ctx.style.green("✓"),
            output::clean(name.trim(), false),
            account.id
        ),
    );
    Ok(())
}

fn rename(ctx: &mut Ctx, which: &str, name: &str) -> Result<()> {
    let mail = ctx.connect()?;
    let account = ctx.chosen_account(&mail)?;
    let found = resolve::mailbox(&mail, ctx, which, account.as_ref().map(|a| &a.id))?;
    mail.rename_mailbox(found.id, name)?;
    let settled = ctx.settle(
        &mail,
        &Wait {
            accounts: vec![found.account.clone()],
            doing: format!("Renaming {}", found.name),
            ..Wait::default()
        },
        None,
    )?;
    finish(
        ctx,
        &settled,
        json!({"renamed": found.id, "from": found.path, "to": name.trim()}),
        format!(
            "{} Renamed {} to {}.",
            ctx.style.green("✓"),
            output::clean(&found.path, false),
            output::clean(name.trim(), false)
        ),
    );
    Ok(())
}

fn delete(ctx: &mut Ctx, which: &str, force: bool) -> Result<()> {
    let mail = ctx.mail()?;
    let account = ctx.chosen_account(&mail)?;
    let found = resolve::mailbox(&mail, ctx, which, account.as_ref().map(|a| &a.id))?;
    if found.role != Role::Custom {
        return Err(CliError::usage(format!(
            "{} can't be deleted.",
            found.title()
        )));
    }
    ctx.confirm(
        &format!(
            "Delete the mailbox {} ({} messages) from {}? On most servers its mail goes too.",
            found.path, found.total, found.account
        ),
        force,
    )?;
    let mail = ctx.connect()?;
    mail.delete_mailbox(found.id)?;
    let settled = ctx.settle(
        &mail,
        &Wait {
            accounts: vec![found.account.clone()],
            doing: format!("Deleting {}", found.name),
            ..Wait::default()
        },
        None,
    )?;
    finish(
        ctx,
        &settled,
        json!({"deleted": found.id, "path": found.path}),
        format!(
            "{} Deleted {}.",
            ctx.style.green("✓"),
            output::clean(&found.path, false)
        ),
    );
    Ok(())
}
