//! Each command, by the part of the app it matches.

pub mod accounts;
pub mod act;
pub mod config;
pub mod list;
pub mod mailboxes;
pub mod rules;
pub mod show;
pub mod sync;
pub mod write;

use crate::cli::Command;
use crate::ctx::Ctx;
use crate::error::Result;

pub fn run(ctx: &mut Ctx, command: Command) -> Result<()> {
    use monomail_core::actions::Action;
    match command {
        Command::Accounts { command } => accounts::run(ctx, command),
        Command::Mailboxes { command } => mailboxes::run(ctx, command),
        Command::Ls(args) => list::ls(ctx, args),
        Command::Search(args) => list::search(ctx, args),
        Command::Show(args) => show::show(ctx, args),
        Command::Attachments { command } => show::attachments(ctx, command),
        Command::Archive(t) => act::simple(ctx, "archive", &t.ids, Action::Archive),
        Command::Unarchive(t) => act::simple(ctx, "unarchive", &t.ids, Action::Unarchive),
        Command::Trash(t) => act::simple(ctx, "trash", &t.ids, Action::Trash),
        Command::Junk(args) => act::simple(
            ctx,
            if args.not { "not_junk" } else { "junk" },
            &args.targets.ids,
            Action::Junk { junk: !args.not },
        ),
        Command::Move(args) => act::move_to(ctx, &args.targets.ids, &args.to),
        Command::Label(args) => act::label(ctx, &args),
        Command::Mark(args) => {
            let read = args.state == crate::cli::ReadState::Read;
            act::simple(
                ctx,
                if read { "read" } else { "unread" },
                &args.targets.ids,
                Action::Read { read },
            )
        }
        Command::Star(t) => act::simple(ctx, "star", &t.ids, Action::Star { starred: true }),
        Command::Unstar(t) => act::simple(ctx, "unstar", &t.ids, Action::Star { starred: false }),
        Command::Mute(t) => act::simple(ctx, "mute", &t.ids, Action::Mute { muted: true }),
        Command::Unmute(t) => act::simple(ctx, "unmute", &t.ids, Action::Mute { muted: false }),
        Command::Snooze(args) => act::snooze(ctx, &args.targets.ids, &args.until),
        Command::Unsnooze(t) => {
            act::simple(ctx, "unsnooze", &t.ids, Action::Snooze { until: None })
        }
        Command::Delete(args) => act::delete(ctx, &args.targets.ids, args.force),
        Command::Undo(args) => act::undo(ctx, args),
        Command::Unsubscribe(m) => act::unsubscribe(ctx, &m.id),
        Command::Rsvp(args) => act::rsvp(ctx, &args),
        Command::Send(args) => write::send(ctx, args),
        Command::Reply(args) => {
            let all = args.all;
            write::reply(ctx, args, all)
        }
        Command::ReplyAll(args) => write::reply(ctx, args, true),
        Command::Forward(args) => write::forward(ctx, args),
        Command::Drafts { command } => write::drafts(ctx, command),
        Command::Outbox { command } => write::outbox(ctx, command),
        Command::Rules { command } => rules::run(ctx, command),
        Command::Sync => sync::run(ctx),
        // Handled before a context is made.
        Command::Config { .. } | Command::Mcp { .. } => Ok(()),
    }
}
