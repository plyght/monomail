//! Turning what's typed into what the store knows: message ids, mailboxes,
//! places to list and page cursors.

use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use monomail_core::model::{AccountId, Mailbox, MessageId, Role};
use monomail_core::service::Mail;
use monomail_core::store::View;
use std::io::Read;

/// Message ids from arguments: `1234`, `#1234`, `1,2,3`, or `-` for stdin,
/// which takes one per line (the first column of `--plain`) or JSON Lines
/// with an `"id"`.
pub fn ids(args: &[String]) -> Result<Vec<MessageId>> {
    let mut out = Vec::new();
    for arg in args {
        if arg == "-" {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            out.extend(ids_in(&text)?);
            continue;
        }
        for part in arg.split(',').filter(|p| !p.trim().is_empty()) {
            out.push(id(part)?);
        }
    }
    if out.is_empty() {
        return Err(CliError::usage("No message ids were given.")
            .hint("Find them with `mm ls` or `mm search`."));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|id| seen.insert(*id));
    Ok(out)
}

/// Ids from text piped in.
pub fn ids_in(text: &str) -> Result<Vec<MessageId>> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with('{') {
            let value: serde_json::Value = serde_json::from_str(line).map_err(|e| {
                CliError::usage(format!("A line of JSON on stdin doesn't parse: {e}"))
            })?;
            match value.get("id").and_then(serde_json::Value::as_i64) {
                Some(id) => out.push(id),
                None => return Err(CliError::usage("A line of JSON on stdin has no \"id\".")),
            }
        } else {
            let first = line.split_whitespace().next().unwrap_or(line);
            out.push(id(first)?);
        }
    }
    Ok(out)
}

/// One message id.
pub fn id(text: &str) -> Result<MessageId> {
    let trimmed = text.trim().trim_start_matches('#');
    trimmed
        .parse::<MessageId>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            CliError::usage(format!("\"{text}\" isn't a message id."))
                .hint("Ids are the numbers `mm ls` and `mm search` print.")
        })
}

/// A mailbox by id, `account:path`, role, name or path; within `account`
/// if given. Several accounts' mailboxes of one name are an error that
/// asks for `--account`.
pub fn mailbox(mail: &Mail, ctx: &Ctx, text: &str, account: Option<&AccountId>) -> Result<Mailbox> {
    let boxes = mail.mailboxes(None)?;
    if let Ok(id) = text.trim().trim_start_matches('#').parse::<i64>()
        && let Some(found) = boxes.iter().find(|b| b.id == id)
    {
        return Ok(found.clone());
    }
    let (account, name) = match text.split_once(':') {
        Some((a, n)) if account.is_none() && !a.is_empty() => match ctx.find_account(mail, a) {
            Ok(found) => (Some(found.id), n),
            Err(_) => (None, text),
        },
        _ => (account.cloned(), text),
    };
    let lower = name.trim().to_lowercase();
    let in_account = |b: &&Mailbox| account.as_ref().is_none_or(|a| &b.account == a);
    let role = Role::parse(&lower).filter(|r| *r != Role::Custom);
    let mut found: Vec<&Mailbox> = boxes
        .iter()
        .filter(in_account)
        .filter(|b| b.path.to_lowercase() == lower || b.name.to_lowercase() == lower)
        .collect();
    if found.is_empty()
        && let Some(role) = role
    {
        found = boxes
            .iter()
            .filter(in_account)
            .filter(|b| b.role == role)
            .collect();
    }
    match found.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(
            CliError::not_found(format!("There's no mailbox \"{name}\"."))
                .hint("See them with `mm mailboxes`."),
        ),
        many => {
            // One name in several accounts.
            let accounts: Vec<String> = many.iter().map(|b| b.account.0.clone()).collect();
            Err(CliError::usage(format!(
                "\"{name}\" is in several accounts: {}.",
                accounts.join(", ")
            ))
            .hint(format!(
                "Say which with --account, or as {}:{name}.",
                accounts[0]
            )))
        }
    }
}

/// Where `mm ls` looks.
pub fn place(
    mail: &Mail,
    ctx: &Ctx,
    text: Option<&str>,
    account: Option<&AccountId>,
) -> Result<View> {
    let text = text.unwrap_or("inbox");
    let lower = text.trim().to_lowercase();
    let role_view = |role: Role| -> Result<View> {
        match account {
            Some(account) => {
                let found = mail
                    .store()
                    .mailbox_with_role(account, role)?
                    .ok_or_else(|| {
                        CliError::not_found(format!("{account} has no {} mailbox.", role.name()))
                    })?;
                Ok(View::Mailbox { id: found.id })
            }
            None => Ok(View::Role { role }),
        }
    };
    match lower.as_str() {
        "starred" | "flagged" => Ok(View::Starred),
        "snoozed" => Ok(View::Snoozed),
        "everything" | "all" | "all mail" if account.is_none() => Ok(View::Everything),
        _ => {
            // A mailbox named like a role ("Archive") is that role's.
            if let Some(role) = Role::parse(&lower)
                && role != Role::Custom
            {
                return role_view(role);
            }
            let found = mailbox(mail, ctx, text, account)?;
            Ok(View::Mailbox { id: found.id })
        }
    }
}

/// A page cursor: the last row's date and id, as `date.id`.
pub fn cursor(date: i64, id: MessageId) -> String {
    format!("{date}.{id}")
}

pub fn parse_cursor(text: &str) -> Result<(i64, MessageId)> {
    text.split_once('.')
        .and_then(|(d, i)| Some((d.parse().ok()?, i.parse().ok()?)))
        .ok_or_else(|| {
            CliError::usage(format!("\"{text}\" isn't a cursor."))
                .hint("Use the cursor of the last row of the page before.")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_come_in_many_shapes() {
        assert_eq!(
            ids(&["12".into(), "#13,14".into(), "12".into()]).unwrap(),
            [12, 13, 14]
        );
        assert!(ids(&["abc".into()]).is_err());
        assert!(ids(&["0".into()]).is_err());
        assert_eq!(
            ids_in("5\tthread\n\n{\"id\": 6, \"subject\": \"x\"}\n7 rest").unwrap(),
            [5, 6, 7]
        );
        assert!(ids_in("{\"nope\": 1}").is_err());
    }

    #[test]
    fn cursors_round_trip() {
        assert_eq!(
            parse_cursor(&cursor(1_765_290_000, 812)).unwrap(),
            (1_765_290_000, 812)
        );
        assert!(parse_cursor("nope").is_err());
    }
}
