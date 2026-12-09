//! `mm show` and `mm attachments`: reading a message, its conversation and
//! its files.

use crate::cli::{AttachmentsCommand, ShowArgs};
use crate::ctx::Ctx;
use crate::error::{CliError, Result};
use crate::output::{self, Mode, Style, clean, field, json_line};
use crate::resolve;
use crate::shapes::{AttachmentOut, MessageOut, body_text, mailbox_names};
use crate::term::{self, Spinner};
use chrono::{Local, TimeZone};
use monomail_core::model::{Address, Message, MessageId};
use monomail_core::service::Mail;
use monomail_core::{Error, ErrorCode};
use std::collections::HashMap;
use std::io::Write;

type Names = HashMap<i64, String>;

/// Runs `read` on the mail here; if the body hasn't downloaded, connects
/// and runs it again, which fetches it.
pub fn fetch<T>(ctx: &mut Ctx, read: impl Fn(&Mail) -> Result<T, Error>) -> Result<T> {
    let mail = ctx.mail()?;
    match read(&mail) {
        Err(e) if e.code == ErrorCode::Network && !ctx.live() => {
            if ctx.offline {
                return Err(CliError::from(e).hint("Run it without --offline to download it."));
            }
            let mail = ctx.connect()?;
            let mut spinner = Spinner::new(ctx.progress);
            spinner.tick("Downloading the message…");
            let result = read(&mail);
            spinner.clear();
            Ok(result?)
        }
        other => Ok(other?),
    }
}

pub fn show(ctx: &mut Ctx, args: ShowArgs) -> Result<()> {
    let id = resolve::id(&args.id)?;
    if args.raw || args.headers {
        fetch(ctx, |mail| mail.message(id))?;
        let (raw, _) = ctx.mail()?.store().raw(id)?;
        let bytes = if args.headers { head(&raw) } else { &raw[..] };
        let mut out = std::io::stdout().lock();
        if ctx.mode == Mode::Json {
            let text = String::from_utf8_lossy(bytes);
            let key = if args.headers { "headers" } else { "raw" };
            json_line(&serde_json::json!({ "id": id, key: text }));
        } else {
            out.write_all(bytes)?;
            if args.headers {
                out.write_all(b"\n")?;
            }
        }
        return mark_read(ctx, args.mark_read, id);
    }
    let ids: Vec<MessageId> = if args.thread {
        let thread = ctx.mail()?.thread_of(id)?;
        ctx.mail()?
            .thread(thread)?
            .into_iter()
            .map(|s| s.id)
            .collect()
    } else {
        vec![id]
    };
    let mut messages = Vec::new();
    for id in &ids {
        if args.html {
            let remote = args.remote;
            let reading = fetch(ctx, |mail| mail.read(*id, remote))?;
            messages.push((reading.message, reading.html));
        } else {
            messages.push((fetch(ctx, |mail| mail.message(*id))?, None));
        }
    }
    let names = mailbox_names(&*ctx.mail()?);
    match ctx.mode {
        Mode::Json => {
            let outs: Vec<MessageOut> = messages
                .iter()
                .map(|(m, html)| {
                    let mut out = MessageOut::of(m, &names);
                    if let Some(clean) = html {
                        out.html = Some(clean.html.clone());
                        out.remote_blocked = Some(clean.blocked);
                    }
                    out
                })
                .collect();
            if args.thread {
                let thread = messages.first().map(|(m, _)| m.summary.thread);
                json_line(&serde_json::json!({ "thread": thread, "messages": outs }));
            } else if let Some(out) = outs.first() {
                json_line(out);
            }
        }
        Mode::Plain | Mode::Human if args.html => {
            for (m, html) in &messages {
                match html {
                    Some(clean) => {
                        println!("{}", clean.html);
                        if clean.blocked > 0 {
                            ctx.say(&format!(
                                "{} held back; --remote shows them, and tells the sender you read it.",
                                output::count(clean.blocked, "remote image", "remote images")
                            ));
                        }
                    }
                    None => println!("<pre>{}</pre>", monomail_core::html::escape(&body_text(m))),
                }
            }
        }
        Mode::Plain | Mode::Human => {
            let style = if ctx.mode == Mode::Human {
                ctx.style
            } else {
                Style { color: false }
            };
            let mut text = String::new();
            if args.thread && messages.len() > 1 {
                let first = &messages[0].0;
                text.push_str(&style.bold(&subject(first)));
                text.push_str(&style.dim(&format!("  {} messages", messages.len())));
                text.push('\n');
                for (m, _) in &messages {
                    text.push('\n');
                    text.push_str(&rule(ctx, style, m));
                    text.push_str(&headers(ctx, style, m, false, &names));
                    text.push('\n');
                    text.push_str(&body(style, m));
                }
            } else if let Some((m, _)) = messages.first() {
                text.push_str(&style.bold(&subject(m)));
                text.push('\n');
                text.push_str(&headers(ctx, style, m, true, &names));
                text.push('\n');
                text.push_str(&body(style, m));
            }
            page(ctx, &text)?;
        }
    }
    mark_read(ctx, args.mark_read, id)
}

fn mark_read(ctx: &mut Ctx, mark: bool, id: MessageId) -> Result<()> {
    if !mark {
        return Ok(());
    }
    super::act::apply_quietly(
        ctx,
        &[id],
        &monomail_core::actions::Action::Read { read: true },
    )
}

/// A message's header block, up to the blank line.
fn head(raw: &[u8]) -> &[u8] {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 2)
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|i| i + 1))
        .unwrap_or(raw.len());
    &raw[..end]
}

fn subject(m: &Message) -> String {
    let s = clean(&m.summary.subject, false);
    if s.trim().is_empty() {
        "(no subject)".into()
    } else {
        s
    }
}

fn people(list: &[Address]) -> String {
    clean(
        &list
            .iter()
            .map(Address::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        false,
    )
}

fn long_date(ctx: &Ctx, ts: i64) -> String {
    let at = Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|t| t.format("%a, %b %-d, %Y %H:%M").to_string())
        .unwrap_or_default();
    format!("{at} ({})", output::relative(ts, ctx.now))
}

/// `── Ann Smith · Dec 9 14:05 · 1234 ─────`
fn rule(ctx: &Ctx, style: Style, m: &Message) -> String {
    let s = &m.summary;
    let label = format!(
        "── {} · {} · {} ",
        clean(s.from.display(), false),
        output::date(s.date, ctx.config.cli.dates, ctx.now),
        s.id
    );
    let fill = term::width().min(100).saturating_sub(output::width(&label));
    let line = format!("{label}{}", "─".repeat(fill));
    format!(
        "{}\n",
        if s.flags.seen {
            style.dim(&line)
        } else {
            style.bold(&line)
        }
    )
}

fn headers(ctx: &Ctx, style: Style, m: &Message, full: bool, names: &Names) -> String {
    let s = &m.summary;
    let mut out = String::new();
    let mut line = |key: &str, value: String| {
        if !value.trim().is_empty() {
            out.push_str(&format!("{} {value}\n", style.dim(&format!("{key:<8}"))));
        }
    };
    line("From", clean(&s.from.to_string(), false));
    line("To", people(&s.to));
    line("Cc", people(&m.cc));
    if full {
        line("Date", long_date(ctx, s.date));
        let mut places = Vec::new();
        if let Some(name) = names.get(&s.mailbox) {
            places.push(clean(name, false));
        }
        places.extend(s.labels.iter().map(|l| clean(l, false)));
        line("In", places.join(" · "));
        line(
            "Id",
            format!("{}  {}", s.id, style.dim(&format!("thread {}", s.thread))),
        );
    }
    if let Some(until) = s.snoozed_until {
        line("Snoozed", format!("until {}", long_date(ctx, until)));
    }
    let listed: Vec<_> = m.attachments.iter().filter(|a| !a.inline).collect();
    for (i, a) in listed.iter().enumerate() {
        line(
            if i == 0 { "Files" } else { "" },
            format!(
                "{}  {}  {}",
                a.index,
                clean(&a.name, false),
                style.dim(&format!("{}, {}", a.mime, output::size(a.size)))
            ),
        );
    }
    if !listed.is_empty() && full {
        line(
            "",
            style.dim(&format!("Save with `mm attachments save {}`.", s.id)),
        );
    }
    let security = &m.security;
    if security.encrypted || security.signed {
        let mut words = Vec::new();
        if security.encrypted {
            words.push("encrypted".to_string());
        }
        if security.signed {
            words.push(match security.verified {
                Some(true) => style.green("signed, verified"),
                Some(false) => style.red("signed, signature doesn't match"),
                None => "signed, no key to check".into(),
            });
        }
        line("Security", words.join(", "));
    }
    if let Some(invite) = &m.invite {
        line(
            "Invite",
            format!(
                "{} · {}{}",
                clean(&invite.summary, false),
                clean(&invite.start, false),
                invite
                    .location
                    .as_deref()
                    .map(|l| format!(" · {}", clean(l, false)))
                    .unwrap_or_default()
            ),
        );
        line(
            "",
            style.dim(&format!(
                "Answer with `mm rsvp {} accept|maybe|decline`.",
                s.id
            )),
        );
    }
    if m.unsubscribe.is_some() && full {
        line(
            "List",
            style.dim(&format!("Leave it with `mm unsubscribe {}`.", s.id)),
        );
    }
    out
}

fn body(style: Style, m: &Message) -> String {
    let text = clean(&body_text(m), true);
    let mut out = String::new();
    for line in text.trim_end().lines() {
        if line.starts_with('>') {
            out.push_str(&style.dim(line));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if out.trim().is_empty() {
        out = style.dim("(no text)\n");
    }
    out
}

/// Prints `text`, through a pager when it's longer than the terminal.
fn page(ctx: &Ctx, text: &str) -> Result<()> {
    let tall = term::height().is_some_and(|rows| text.lines().count() + 1 > rows);
    let pager = ctx
        .config
        .cli
        .pager
        .clone()
        .or_else(|| std::env::var("PAGER").ok())
        .unwrap_or_else(|| "less -FRX".into());
    if ctx.mode != Mode::Human || !tall || !term::stdout_is_tty() || pager.trim().is_empty() {
        print!("{text}");
        return Ok(());
    }
    let child = std::process::Command::new("sh")
        .arg("-c")
        .arg(&pager)
        .stdin(std::process::Stdio::piped())
        .spawn();
    match child {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                // The pager may quit before reading it all.
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
        Err(_) => print!("{text}"),
    }
    Ok(())
}

pub fn attachments(ctx: &mut Ctx, command: AttachmentsCommand) -> Result<()> {
    match command {
        AttachmentsCommand::List { id, inline } => {
            let id = resolve::id(&id)?;
            let message = fetch(ctx, |mail| mail.message(id))?;
            let list: Vec<_> = message
                .attachments
                .iter()
                .filter(|a| inline || !a.inline)
                .collect();
            match ctx.mode {
                Mode::Json => {
                    for a in list {
                        json_line(&AttachmentOut::of(a));
                    }
                }
                Mode::Plain => {
                    for a in list {
                        println!(
                            "{}\t{}\t{}\t{}",
                            a.index,
                            field(&a.name),
                            field(&a.mime),
                            a.size
                        );
                    }
                }
                Mode::Human => {
                    if list.is_empty() {
                        println!("No attachments.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = list
                        .iter()
                        .map(|a| {
                            vec![
                                ctx.style.bold(&a.index.to_string()),
                                clean(&a.name, false),
                                ctx.style.dim(&a.mime),
                                output::size(a.size),
                            ]
                        })
                        .collect();
                    print!(
                        "{}",
                        output::table(ctx.style, &["#", "NAME", "TYPE", "SIZE"], &rows)
                    );
                }
            }
            Ok(())
        }
        AttachmentsCommand::Save {
            id,
            index,
            dir,
            inline,
        } => {
            let id = resolve::id(&id)?;
            let dir = dir.unwrap_or_else(|| ".".into());
            if !dir.is_dir() {
                return Err(CliError::not_found(format!(
                    "There's no folder {}.",
                    dir.display()
                )));
            }
            let message = fetch(ctx, |mail| mail.message(id))?;
            let chosen: Vec<_> = if index.is_empty() {
                message
                    .attachments
                    .iter()
                    .filter(|a| inline || !a.inline)
                    .map(|a| a.index)
                    .collect()
            } else {
                for i in &index {
                    if !message.attachments.iter().any(|a| a.index == *i) {
                        return Err(CliError::not_found(format!(
                            "The message has no attachment {i}."
                        ))
                        .hint(format!("See them with `mm attachments list {id}`.")));
                    }
                }
                index
            };
            if chosen.is_empty() {
                return Err(CliError::not_found("The message has no attachments."));
            }
            let mut saved = Vec::new();
            for i in chosen {
                let path = fetch(ctx, |mail| mail.save_attachment(id, i, &dir))?;
                saved.push((i, path));
            }
            match ctx.mode {
                Mode::Json => {
                    for (i, path) in &saved {
                        json_line(&serde_json::json!({ "index": i, "path": path }));
                    }
                }
                Mode::Plain => {
                    for (_, path) in &saved {
                        println!("{}", path.display());
                    }
                }
                Mode::Human => {
                    for (_, path) in &saved {
                        println!("{} Saved {}", ctx.style.green("✓"), path.display());
                    }
                }
            }
            Ok(())
        }
    }
}
