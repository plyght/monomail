//! Writing: send, reply, reply-all, forward, drafts and the outbox. Sending
//! waits out Undo Send with a countdown that Ctrl-C cancels.

use crate::cli::{DraftsCommand, ForwardArgs, OutboxCommand, People, ReplyArgs, SendArgs, Writing};
use crate::commands::show::fetch;
use crate::ctx::{Ctx, Wait};
use crate::editor;
use crate::error::{CliError, Kind, Result};
use crate::output::{self, Mode, clean, field, json_line};
use crate::resolve;
use crate::shapes::{DraftOut, OutboxOut, SentOut, state_name};
use crate::term::{CatchInterrupt, Spinner};
use monomail_core::compose::{self, Draft};
use monomail_core::model::Address;
use monomail_core::service::When;
use std::io::Read;
use std::time::Duration;

fn addresses(list: &[String]) -> Result<Vec<Address>> {
    let mut out = Vec::new();
    for item in list {
        let parsed = Address::parse_list(item);
        if parsed.is_empty() && !item.trim().is_empty() {
            return Err(CliError::usage(format!(
                "\"{item}\" isn't an email address."
            )));
        }
        out.extend(parsed);
    }
    Ok(out)
}

fn read_body(arg: &str) -> Result<String> {
    if arg != "-" {
        return Ok(arg.to_string());
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

/// Fills in `draft` from the flags, or the editor when there's no body.
fn prepare(
    ctx: &Ctx,
    mut draft: Draft,
    people: &People,
    subject: Option<&str>,
    writing: &Writing,
) -> Result<Draft> {
    draft.to.extend(addresses(&people.to)?);
    draft.cc.extend(addresses(&people.cc)?);
    draft.bcc.extend(addresses(&people.bcc)?);
    if let Some(subject) = subject {
        draft.subject = subject.to_string();
    }
    for path in &writing.attach {
        let path = editor::expand(&path.to_string_lossy());
        let path = path
            .canonicalize()
            .map_err(|e| CliError::not_found(format!("Can't attach {}: {e}.", path.display())))?;
        draft.attachments.push(compose::attach_file(path)?);
    }
    draft.sign |= writing.sign;
    draft.encrypt |= writing.encrypt;
    match &writing.body {
        Some(body) => {
            let body = read_body(body)?;
            draft.body = format!("{}{}", body.trim_end(), draft.body);
        }
        None if ctx.interactive => {
            let before = draft.clone();
            let text = editor::edit(&ctx.config, &editor::draft_to_text(&draft), ".eml")?;
            draft = editor::text_to_draft(&text, draft)?;
            if draft.to.is_empty() && draft.body.trim() == before.body.trim() {
                return Err(CliError::new(
                    Kind::Declined,
                    "Nothing was written, so nothing was sent.",
                ));
            }
        }
        None => {
            return Err(CliError::usage("There's no message to send.")
                .hint("Give it with --body TEXT, or --body - to read it from stdin."));
        }
    }
    Ok(draft)
}

pub fn send(ctx: &mut Ctx, args: SendArgs) -> Result<()> {
    let mail = ctx.mail()?;
    let from = args.from.clone().or_else(|| ctx.account.clone());
    let draft = match &from {
        Some(from) => {
            let account = ctx.find_account(&mail, from)?;
            let mut draft = Draft::new(&account);
            if let Some(identity) = account
                .identities()
                .into_iter()
                .find(|a| a.email.eq_ignore_ascii_case(from.trim()))
            {
                draft.from = identity;
            }
            draft
        }
        None => mail.new_draft(None).map_err(|e| {
            CliError::from(e).hint("Add an account with `mm accounts add you@example.com`.")
        })?,
    };
    let draft = prepare(
        ctx,
        draft,
        &args.people,
        args.subject.as_deref(),
        &args.writing,
    )?;
    finish(ctx, draft, &args.writing)
}

pub fn reply(ctx: &mut Ctx, args: ReplyArgs, all: bool) -> Result<()> {
    let id = resolve::id(&args.id)?;
    let draft = fetch(ctx, |mail| mail.reply(id, all))?;
    let draft = prepare(ctx, draft, &args.people, None, &args.writing)?;
    finish(ctx, draft, &args.writing)
}

pub fn forward(ctx: &mut Ctx, args: ForwardArgs) -> Result<()> {
    let id = resolve::id(&args.id)?;
    let draft = fetch(ctx, |mail| mail.forward(id))?;
    let draft = prepare(ctx, draft, &args.people, None, &args.writing)?;
    finish(ctx, draft, &args.writing)
}

fn finish(ctx: &mut Ctx, draft: Draft, writing: &Writing) -> Result<()> {
    if writing.draft {
        let mail = ctx.mail()?;
        let id = mail.save_draft(&draft)?;
        match ctx.mode {
            Mode::Json => {
                let mut draft = draft;
                draft.id = Some(id);
                json_line(&DraftOut::of(&draft, Some(ctx.now)));
            }
            Mode::Plain => println!("{id}"),
            Mode::Human => println!(
                "{} Saved as draft {id}. {}",
                ctx.style.green("✓"),
                ctx.style
                    .dim(&format!("Send it with `mm drafts send {id}`."))
            ),
        }
        return Ok(());
    }
    let edited = writing.body.is_none();
    match deliver(ctx, draft.clone(), writing.at.as_deref(), writing.now) {
        // What was written in the editor is never lost to a refusal.
        Err(e) if edited && matches!(e.kind, Kind::Usage | Kind::Declined) => {
            let id = ctx.mail()?.save_draft(&draft)?;
            Err(e.hint(format!(
                "What you wrote is saved as draft {id}: `mm drafts edit {id}`."
            )))
        }
        other => other,
    }
}

/// Sends `draft`: queues it, counts down Undo Send (Ctrl-C takes it back),
/// then waits for the server to take it.
fn deliver(ctx: &mut Ctx, draft: Draft, at: Option<&str>, now: bool) -> Result<()> {
    if let Some(problem) = draft.problem() {
        return Err(CliError::usage(problem));
    }
    if draft.forgot_attachment() && ctx.config.app.check_attachments != Some(false) {
        if ctx.interactive {
            ctx.confirm(
                "It mentions an attachment, but nothing's attached. Send it anyway?",
                false,
            )?;
        } else {
            ctx.warn("It mentions an attachment, but nothing's attached.");
        }
    }
    let mail = ctx.connect()?;
    let delay = if now {
        0
    } else {
        i64::from(ctx.settings(&mail).undo_send)
    };
    let start = monomail_core::now();
    let (send_at, scheduled) = match at {
        Some(text) => (
            crate::time::parse(text, start).map_err(|e| CliError::usage(format!("--at: {e}.")))?,
            true,
        ),
        None => (start + delay, false),
    };
    let out = mail.send(&draft, When::At { at: send_at })?;
    let to: Vec<String> = draft.recipients().map(|a| a.email.clone()).collect();
    let report = |status: &'static str, problem: Option<String>| SentOut {
        outbox_id: out,
        status,
        subject: draft.subject.clone(),
        to: to.clone(),
        send_at: output::iso(send_at),
        problem,
    };
    let subject = clean(&draft.subject, false);
    if scheduled {
        print_sent(ctx, &report("scheduled", None), &format!(
            "Scheduled “{subject}” for {}. {}",
            output::date(send_at, monomail_core::config::DateStyle::Absolute, start),
            ctx.style.dim(&format!(
                "It goes if Monomail is running then, or at the next `mm sync` after. `mm outbox cancel {out}` takes it back."
            ))
        ));
        return Ok(());
    }
    if !ctx.live() {
        print_sent(
            ctx,
            &report("queued", Some("offline".into())),
            &format!(
                "Queued “{subject}” in the outbox ({out}). {}",
                ctx.style
                    .dim("It goes the next time Monomail or `mm sync` runs.")
            ),
        );
        return Ok(());
    }
    let catch = CatchInterrupt::start();
    let mut spinner = Spinner::new(ctx.progress);
    if delay > 0 && !ctx.progress {
        ctx.say(&format!(
            "Sending in {delay}s; Ctrl-C or `mm outbox cancel {out}` stops it."
        ));
    }
    loop {
        if catch.interrupted() {
            spinner.clear();
            return take_back(ctx, out);
        }
        let left = send_at - monomail_core::now();
        if left <= 0 {
            break;
        }
        spinner.show(&format!(
            "Sending “{}” in {left}s {}",
            output::truncate(&subject, 40),
            ctx.style.dim("· Ctrl-C to undo")
        ));
        // Wakes for the server's news, or a tenth of a second.
        ctx.event(Duration::from_millis(100));
    }
    spinner.clear();
    let settled = match ctx.settle(
        &mail,
        &Wait {
            outbox: vec![out],
            doing: "Sending".into(),
            ..Wait::default()
        },
        Some(&catch),
    ) {
        Err(e) if e.kind == Kind::Interrupted => return take_back(ctx, out),
        other => other?,
    };
    if !settled.synced {
        let problem = settled.problem.clone().unwrap_or_default();
        if ctx.mode == Mode::Json {
            json_line(&report("queued", Some(problem.clone())));
        }
        return Err(CliError::new(
            if settled.auth { Kind::Auth } else { Kind::Unreachable },
            format!("Not sent yet: {problem}."),
        )
        .hint(format!(
            "It's in the outbox and goes the next time Monomail or `mm sync` runs; `mm outbox cancel {out}` takes it back."
        )));
    }
    let names = output::truncate(&to.join(", "), 60);
    print_sent(
        ctx,
        &report("sent", None),
        &format!("Sent “{subject}” to {}.", clean(&names, false)),
    );
    Ok(())
}

fn take_back(ctx: &mut Ctx, out: i64) -> Result<()> {
    let mail = ctx.mail()?;
    match mail.cancel_send(out) {
        Ok(draft) => {
            let id = draft.id.map(|i| i.to_string()).unwrap_or_default();
            Err(CliError::new(
                Kind::Interrupted,
                format!("Not sent. It's kept as draft {id}."),
            )
            .hint(format!(
                "`mm drafts edit {id}` to change it, `mm drafts send {id}` to send it."
            )))
        }
        Err(_) => Err(CliError::new(
            Kind::Interrupted,
            "Too late to take it back: it was already on its way.",
        )
        .hint("See whether it went with `mm outbox`.")),
    }
}

fn print_sent(ctx: &Ctx, out: &SentOut, human: &str) {
    match ctx.mode {
        Mode::Json => json_line(out),
        Mode::Plain => println!("{}\t{}", out.outbox_id, out.status),
        Mode::Human => println!("{} {human}", ctx.style.green("✓")),
    }
}

pub fn drafts(ctx: &mut Ctx, command: Option<DraftsCommand>) -> Result<()> {
    match command.unwrap_or(DraftsCommand::List) {
        DraftsCommand::List => {
            let mail = ctx.mail()?;
            let rows = mail.store().drafts()?;
            let drafts: Vec<(Draft, i64)> = rows
                .into_iter()
                .filter_map(|(id, _, body, updated)| {
                    let mut draft: Draft = serde_json::from_str(&body).ok()?;
                    draft.id = Some(id);
                    Some((draft, updated))
                })
                .collect();
            match ctx.mode {
                Mode::Json => {
                    for (d, updated) in &drafts {
                        json_line(&DraftOut::of(d, Some(*updated)));
                    }
                }
                Mode::Plain => {
                    for (d, updated) in &drafts {
                        println!(
                            "{}\t{}\t{}\t{}",
                            d.id.unwrap_or_default(),
                            output::iso(*updated),
                            field(&recipients(d)),
                            field(&d.subject)
                        );
                    }
                }
                Mode::Human => {
                    if drafts.is_empty() {
                        println!("No drafts.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = drafts
                        .iter()
                        .map(|(d, updated)| {
                            vec![
                                ctx.style.bold(&d.id.unwrap_or_default().to_string()),
                                ctx.style.dim(&output::date(
                                    *updated,
                                    ctx.config.cli.dates,
                                    ctx.now,
                                )),
                                output::truncate(&clean(&recipients(d), false), 30),
                                output::truncate(&clean(&subject_of(d), false), 50),
                            ]
                        })
                        .collect();
                    print!(
                        "{}",
                        output::table(ctx.style, &["ID", "SAVED", "TO", "SUBJECT"], &rows)
                    );
                }
            }
            Ok(())
        }
        DraftsCommand::Show { id } => {
            let draft = ctx.mail()?.draft(id)?;
            match ctx.mode {
                Mode::Json => json_line(&DraftOut::of(&draft, None)),
                Mode::Plain | Mode::Human => {
                    let text = editor::draft_to_text(&draft);
                    let text: String = text
                        .lines()
                        .filter(|l| !l.starts_with('#'))
                        .map(|l| format!("{}\n", clean(l, true)))
                        .collect();
                    print!("{text}");
                }
            }
            Ok(())
        }
        DraftsCommand::Edit { id } => {
            if !ctx.interactive {
                return Err(CliError::usage("Editing a draft needs a terminal.")
                    .hint("Or send a new one with `mm send`, and `mm drafts discard` the old."));
            }
            let mail = ctx.mail()?;
            let draft = mail.draft(id)?;
            let text = editor::edit(&ctx.config, &editor::draft_to_text(&draft), ".eml")?;
            let draft = editor::text_to_draft(&text, draft)?;
            mail.save_draft(&draft)?;
            match ctx.mode {
                Mode::Json => json_line(&DraftOut::of(&draft, Some(ctx.now))),
                Mode::Plain => println!("{id}"),
                Mode::Human => println!(
                    "{} Saved draft {id}. {}",
                    ctx.style.green("✓"),
                    ctx.style
                        .dim(&format!("Send it with `mm drafts send {id}`."))
                ),
            }
            Ok(())
        }
        DraftsCommand::Send { id, at, now } => {
            let draft = ctx.mail()?.draft(id)?;
            deliver(ctx, draft, at.as_deref(), now)
        }
        DraftsCommand::Discard { id, force } => {
            let mail = ctx.mail()?;
            let draft = mail.draft(id)?;
            ctx.confirm(
                &format!(
                    "Throw away the draft “{}”?",
                    clean(&subject_of(&draft), false)
                ),
                force,
            )?;
            mail.discard_draft(id)?;
            match ctx.mode {
                Mode::Json => json_line(&serde_json::json!({ "discarded": id })),
                Mode::Plain => println!("{id}"),
                Mode::Human => println!("{} Discarded draft {id}.", ctx.style.green("✓")),
            }
            Ok(())
        }
    }
}

fn recipients(d: &Draft) -> String {
    d.recipients()
        .map(|a| a.email.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn subject_of(d: &Draft) -> String {
    if d.subject.trim().is_empty() {
        "(no subject)".into()
    } else {
        d.subject.clone()
    }
}

pub fn outbox(ctx: &mut Ctx, command: Option<OutboxCommand>) -> Result<()> {
    match command.unwrap_or(OutboxCommand::List) {
        OutboxCommand::List => {
            let list = ctx.mail()?.outbox()?;
            match ctx.mode {
                Mode::Json => {
                    for o in &list {
                        json_line(&OutboxOut::of(o));
                    }
                }
                Mode::Plain => {
                    for o in &list {
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            o.id,
                            state_name(o.state),
                            output::iso(o.send_at),
                            field(&o.envelope.to.join(", ")),
                            field(&o.subject)
                        );
                    }
                }
                Mode::Human => {
                    if list.is_empty() {
                        println!("The outbox is empty.");
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = list
                        .iter()
                        .map(|o| {
                            let state = match o.state {
                                monomail_core::store::OutState::Failed => ctx.style.red("failed"),
                                monomail_core::store::OutState::Sending => {
                                    ctx.style.yellow("sending")
                                }
                                monomail_core::store::OutState::Waiting => "waiting".into(),
                            };
                            let subject = clean(&o.subject, false);
                            let subject = match &o.error {
                                Some(e) => format!(
                                    "{subject} {}",
                                    ctx.style.dim(&format!("({})", clean(e, false)))
                                ),
                                None => subject,
                            };
                            vec![
                                ctx.style.bold(&o.id.to_string()),
                                state,
                                ctx.style.dim(&output::relative(o.send_at, ctx.now)),
                                output::truncate(&clean(&o.envelope.to.join(", "), false), 30),
                                subject,
                            ]
                        })
                        .collect();
                    print!(
                        "{}",
                        output::table(ctx.style, &["ID", "STATE", "SENDS", "TO", "SUBJECT"], &rows)
                    );
                }
            }
            Ok(())
        }
        OutboxCommand::Cancel { id } => {
            let draft = ctx.mail()?.cancel_send(id).map_err(|e| {
                let e = CliError::from(e);
                if e.kind == Kind::NotFound {
                    e.hint("It may have gone already; see `mm outbox`.")
                } else {
                    e
                }
            })?;
            let draft_id = draft.id.unwrap_or_default();
            match ctx.mode {
                Mode::Json => json_line(&serde_json::json!({ "cancelled": id, "draft": draft_id })),
                Mode::Plain => println!("{draft_id}"),
                Mode::Human => println!(
                    "{} Took it back; it's draft {draft_id}. {}",
                    ctx.style.green("✓"),
                    ctx.style
                        .dim(&format!("`mm drafts send {draft_id}` sends it."))
                ),
            }
            Ok(())
        }
        OutboxCommand::Retry { id } => {
            let mail = ctx.connect()?;
            mail.retry_send(id)?;
            let settled = ctx.settle(
                &mail,
                &Wait {
                    outbox: vec![id],
                    doing: "Sending".into(),
                    ..Wait::default()
                },
                None,
            )?;
            match ctx.mode {
                Mode::Json => {
                    json_line(&serde_json::json!({ "retried": id, "synced": settled.synced }))
                }
                Mode::Plain => println!("{id}\t{}", if settled.synced { "sent" } else { "queued" }),
                Mode::Human if settled.synced => println!("{} Sent.", ctx.style.green("✓")),
                Mode::Human => {}
            }
            ctx.report_unsettled(&settled);
            Ok(())
        }
    }
}
