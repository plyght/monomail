//! `mm ls` and `mm search`: conversations, newest first, a page at a time.

use crate::cli::{ListArgs, Page, SearchArgs};
use crate::ctx::Ctx;
use crate::error::Result;
use crate::output::{self, Mode, Style, field, fit, json_line, truncate, width};
use crate::resolve;
use crate::shapes::{MessageRow, mailbox_names};
use monomail_core::config::DateStyle;
use monomail_core::model::Summary;
use monomail_core::search::{self, Query};
use monomail_core::store::{List, View};

pub fn ls(ctx: &mut Ctx, args: ListArgs) -> Result<()> {
    let mail = ctx.mail()?;
    let account = ctx.chosen_account(&mail)?;
    let view = resolve::place(
        &mail,
        ctx,
        args.place.as_deref(),
        account.as_ref().map(|a| &a.id),
    )?;
    let mut query = Query::default();
    if args.unread {
        query.unread = Some(true);
    }
    if args.starred {
        query.starred = Some(true);
    }
    if let (Some(account), false) = (&account, matches!(view, View::Mailbox { .. })) {
        query.account = Some(account.id.0.clone());
    }
    let place = args.place.clone().unwrap_or_else(|| "inbox".into());
    let mut again = vec!["mm ls".to_string()];
    if args.place.is_some() {
        again.push(shell_word(&place));
    }
    if args.unread {
        again.push("--unread".into());
    }
    if args.starred {
        again.push("--starred".into());
    }
    page(ctx, Some(view), query, &args.page, &again, &place)
}

pub fn search(ctx: &mut Ctx, args: SearchArgs) -> Result<()> {
    let mail = ctx.mail()?;
    let text = args.query.join(" ");
    let mut query = search::parse(&text, ctx.now);
    if let Some(account) = ctx.chosen_account(&mail)? {
        query.account = Some(account.id.0);
    }
    let again = vec!["mm search".to_string(), shell_word(&text)];
    page(ctx, None, query, &args.page, &again, &format!("\"{text}\""))
}

/// `text` quoted for a shell, if it needs it.
fn shell_word(text: &str) -> String {
    if text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:@".contains(c))
    {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn page(
    ctx: &mut Ctx,
    view: Option<View>,
    query: Query,
    page: &Page,
    again: &[String],
    what: &str,
) -> Result<()> {
    let mail = ctx.mail()?;
    let limit = page.limit.unwrap_or(ctx.config.cli.page_size).max(1);
    let threaded = !page.messages && ctx.settings(&mail).threaded;
    let after = page
        .cursor
        .as_deref()
        .map(resolve::parse_cursor)
        .transpose()?;
    let mut rows = mail.list(&List {
        view,
        query,
        threaded,
        // One more than asked says whether there's another page.
        limit: limit + 1,
        offset: 0,
        after,
    })?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let names = mailbox_names(&mail);
    let next = rows
        .last()
        .filter(|_| more)
        .map(|s| resolve::cursor(s.date, s.id));
    match ctx.mode {
        Mode::Json => {
            for s in &rows {
                json_line(&MessageRow::of(s, &names));
            }
        }
        Mode::Plain => {
            for s in &rows {
                println!("{}", plain_row(s));
            }
            if let Some(next) = &next
                && !ctx.quiet
            {
                eprintln!("next: {} --cursor {next}", again.join(" "));
            }
        }
        Mode::Human => {
            if rows.is_empty() {
                if mail.accounts().is_empty() {
                    println!("No accounts yet.");
                    println!(
                        "{}",
                        ctx.style
                            .dim("Add one with `mm accounts add you@example.com`.")
                    );
                } else if after.is_some() {
                    println!("That's everything.");
                } else {
                    println!("Nothing in {what}.");
                }
                return Ok(());
            }
            let columns = crate::term::width();
            let id_width = rows
                .iter()
                .map(|s| s.id.to_string().len())
                .max()
                .unwrap_or(1);
            for s in &rows {
                println!(
                    "{}",
                    human_row(
                        s,
                        ctx.style,
                        ctx.config.cli.dates,
                        ctx.now,
                        id_width,
                        columns
                    )
                );
            }
            if let Some(next) = &next {
                println!(
                    "{}",
                    ctx.style
                        .dim(&format!("More: {} --cursor {next}", again.join(" ")))
                );
            }
        }
    }
    Ok(())
}

/// `id  thread  date  from  subject  flags`, tab-separated.
pub fn plain_row(s: &Summary) -> String {
    let mut flags = Vec::new();
    if !s.flags.seen {
        flags.push("unread");
    }
    if s.flags.flagged {
        flags.push("starred");
    }
    if s.has_attachments {
        flags.push("attachment");
    }
    if s.flags.answered {
        flags.push("answered");
    }
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        s.id,
        s.thread,
        output::iso(s.date),
        field(&s.from.email),
        field(&s.subject),
        if flags.is_empty() {
            "-".to_string()
        } else {
            flags.join(",")
        }
    )
}

/// `●★ 1234  3h ago      Ann Smith         Subject (3) — snippet`
pub fn human_row(
    s: &Summary,
    style: Style,
    dates: DateStyle,
    now: i64,
    id_width: usize,
    columns: usize,
) -> String {
    let unread = !s.flags.seen;
    let marks = format!(
        "{}{}",
        if unread {
            style.blue("●")
        } else {
            " ".into()
        },
        if s.flags.flagged {
            style.yellow("★")
        } else {
            " ".into()
        }
    );
    let id = format!("{:>id_width$}", s.id);
    let date_text = output::date(s.date, dates, now);
    let date_width = match dates {
        DateStyle::Relative => 10,
        DateStyle::Absolute => 16,
        DateStyle::Iso => 20,
    };
    let date = fit(&date_text, date_width);
    let from_text = output::clean(s.from.display(), false);
    let from = fit(&from_text, 18);
    let mut subject = output::clean(&s.subject, false);
    if subject.trim().is_empty() {
        subject = "(no subject)".into();
    }
    let mut extra = String::new();
    if s.thread_count > 1 {
        extra.push_str(&format!(" ({})", s.thread_count));
    }
    if s.has_attachments {
        extra.push_str(" +");
    }
    if let Some(until) = s.snoozed_until {
        extra.push_str(&format!(" · back {}", output::relative(until, now)));
    }
    // 2 marks, a space, the id, then two spaces between columns.
    let used = 3 + id_width + 2 + date_width + 2 + 18 + 2;
    let room = columns.saturating_sub(used).max(20);
    let subject_room = room.saturating_sub(width(&extra));
    let subject = truncate(&subject, subject_room.max(8));
    let snippet_room = room.saturating_sub(width(&subject) + width(&extra) + 3);
    let snippet = output::clean(&s.snippet, false);
    let snippet = if snippet_room > 8 && !snippet.trim().is_empty() {
        style.dim(&format!(" — {}", truncate(snippet.trim(), snippet_room)))
    } else {
        String::new()
    };
    let (from, subject) = if unread {
        (style.bold(&from), style.bold(&subject))
    } else {
        (from, subject)
    };
    format!(
        "{marks} {}  {}  {from}  {subject}{}{snippet}",
        style.dim(&id),
        style.dim(&date),
        style.dim(&extra)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use monomail_core::model::{AccountId, Address, Flags};

    fn summary() -> Summary {
        Summary {
            id: 42,
            account: AccountId("me".into()),
            thread: 7,
            mailbox: 1,
            from: Address::new(Some("Ann\x1b[31m Smith"), "ann@example.com"),
            to: vec![],
            subject: "Quarterly\tplan".into(),
            snippet: "Let's meet".into(),
            date: 1_765_290_000,
            flags: Flags::default(),
            has_attachments: true,
            labels: vec![],
            thread_count: 3,
            snoozed_until: None,
            send_at: None,
        }
    }

    #[test]
    fn plain_rows_are_tab_separated_and_one_line() {
        let row = plain_row(&summary());
        assert_eq!(
            row,
            "42\t7\t2025-12-09T14:20:00Z\tann@example.com\tQuarterly plan\tunread,attachment"
        );
    }

    #[test]
    fn human_rows_fit_the_terminal_and_strip_escapes() {
        let row = human_row(
            &summary(),
            Style { color: false },
            DateStyle::Iso,
            1_765_300_000,
            2,
            80,
        );
        assert!(
            row.starts_with("●  42  2025-12-09T14:20:00Z  Ann[31m Smith"),
            "{row}"
        );
        assert!(!row.contains('\x1b'));
        assert!(row.contains("Quarterly plan (3) +"), "{row}");
        assert!(width(&row) <= 80, "{} > 80: {row}", width(&row));
        let colored = human_row(&summary(), Style { color: true }, DateStyle::Iso, 0, 2, 80);
        assert!(colored.contains("\x1b[1m"));
    }

    #[test]
    fn shell_words_are_quoted_when_needed() {
        assert_eq!(shell_word("inbox"), "inbox");
        assert_eq!(shell_word("from:ann it's"), "'from:ann it'\\''s'");
    }
}
