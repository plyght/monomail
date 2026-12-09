//! The command line: every command, flag and example, as `--help` shows them.

use clap::{Args, Parser, Subcommand, ValueEnum};

const ABOUT: &str = "Your mail from the command line: read, triage, write and send, through \
the same code as the Monomail app.";

const LONG_ABOUT: &str = "Your mail from the command line: read, triage, write and send, through \
the same code as the Monomail app.

Output is for people in a terminal, plain tab-separated text when piped, and JSON with --json \
(JSON Lines for lists). Changes show at once and reach the server before mm exits; with \
--offline they wait in the queue for the app or `mm sync`.

Message ids are the numbers `mm ls` and `mm search` print. Commands that take ids also take - \
to read them from stdin, one per line or as JSON Lines with an \"id\".";

const EXAMPLES: &str = "\
Examples:
  mm ls                              The inbox, newest first
  mm ls --unread --limit 10          Ten unread conversations
  mm search from:ann has:attachment  Search as the app does
  mm show 1234 --thread              Read a whole conversation
  mm archive 1234 1240               Archive two conversations
  mm undo                            Put back the last change
  mm send --to ann@example.com --subject Hi --body 'See you at 5'
  mm ls --unread --json | jq .id     Ids for a script

Exit status: 0 ok, 1 failed, 2 usage, 3 not found, 4 sign-in needed,
5 server unreachable, 6 unsupported, 7 declined, 130 interrupted.

Config: `mm config path`. Docs: docs/config.md and skills/monomail/SKILL.md.";

#[derive(Debug, Parser)]
#[command(
    name = "mm",
    version = monomail_core::VERSION,
    about = ABOUT,
    long_about = LONG_ABOUT,
    after_help = EXAMPLES,
    propagate_version = true,
    disable_help_subcommand = true,
    arg_required_else_help = true,
    max_term_width = 100
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Args, Clone, Default)]
pub struct Global {
    /// Print JSON for scripts and agents; lists print one object a line
    #[arg(long, global = true, conflicts_with = "plain")]
    pub json: bool,
    /// Print plain tab-separated text, for grep, cut and awk
    #[arg(long, global = true)]
    pub plain: bool,
    /// No colors (NO_COLOR and TERM=dumb work too)
    #[arg(long, global = true)]
    pub no_color: bool,
    /// Never prompt or open an editor; fail instead
    #[arg(long, global = true)]
    pub no_input: bool,
    /// Say less: no progress or confirmations on stderr
    #[arg(short, long, global = true)]
    pub quiet: bool,
    /// Don't connect: read what's on this computer and queue changes for later
    #[arg(long, global = true)]
    pub offline: bool,
    /// Seconds to wait for the server [default: 60, or cli.timeout]
    #[arg(long, global = true, value_name = "SECONDS")]
    pub timeout: Option<u64>,
    /// The account to use: its id, address, label or alias
    #[arg(short, long, global = true, value_name = "ACCOUNT")]
    pub account: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List, add and remove accounts
    #[command(after_help = "\
Examples:
  mm accounts
  mm accounts add jo@icloud.com
  mm accounts add jo@proton.me --preset proton --password-stdin < bridge-password
  mm accounts remove work")]
    Accounts {
        #[command(subcommand)]
        command: Option<AccountsCommand>,
    },

    /// List, create, rename and delete mailboxes
    #[command(after_help = "\
Examples:
  mm mailboxes
  mm mailboxes --account work
  mm mailboxes create Receipts --account work
  mm mailboxes rename Receipts 'Receipts 2026'
  mm mailboxes delete 'Receipts 2026'")]
    Mailboxes {
        #[command(subcommand)]
        command: Option<MailboxesCommand>,
    },

    /// List conversations in a place: the inbox unless you name another
    #[command(
        visible_alias = "list",
        after_help = "\
Places: inbox, starred, snoozed, drafts, sent, archive, all, junk, trash,
or a mailbox's name, path or id (see `mm mailboxes`).

Examples:
  mm ls
  mm ls --unread
  mm ls sent --limit 5
  mm ls Receipts --account work
  mm ls --cursor 1765290000.812   The next page, from the last row's cursor"
    )]
    Ls(ListArgs),

    /// Search mail with the app's query language
    #[command(after_help = "\
Query: words and \"quoted phrases\", plus from: to: cc: subject: has:attachment
is:unread is:read is:starred in:sent label:work after:2026-01-01 before:7d
larger:5M smaller:200k filename:pdf account:work

Examples:
  mm search invoice
  mm search from:ann subject:\"q3 plan\" after:30d
  mm search is:unread has:attachment --json")]
    Search(SearchArgs),

    /// Read a message, or with --thread its whole conversation
    #[command(after_help = "\
Examples:
  mm show 1234
  mm show 1234 --thread
  mm show 1234 --html > message.html
  mm show 1234 --raw > message.eml
  mm show 1234 --json | jq -r .text")]
    Show(ShowArgs),

    /// List and save a message's attachments
    #[command(after_help = "\
Examples:
  mm attachments list 1234
  mm attachments save 1234 --dir ~/Downloads
  mm attachments save 1234 --index 2")]
    Attachments {
        #[command(subcommand)]
        command: AttachmentsCommand,
    },

    /// Archive conversations: out of the inbox
    #[command(
        after_help = "Examples:\n  mm archive 1234\n  mm ls --unread --plain | cut -f1 | mm archive -"
    )]
    Archive(Targets),
    /// Move conversations back to the inbox
    #[command(after_help = "Examples:\n  mm unarchive 1234")]
    Unarchive(Targets),
    /// Move conversations to the Trash
    #[command(after_help = "Examples:\n  mm trash 1234 1240\n  mm undo")]
    Trash(Targets),
    /// Mark conversations as junk, or with --not as not junk
    #[command(after_help = "Examples:\n  mm junk 1234\n  mm junk --not 1234")]
    Junk(JunkArgs),
    /// Move conversations to a mailbox
    #[command(
        after_help = "Examples:\n  mm move 1234 --to Receipts\n  mm move 1234 1240 --to archive"
    )]
    Move(MoveArgs),
    /// Add or remove a label (Gmail and JMAP accounts)
    #[command(
        after_help = "Examples:\n  mm label 1234 --add Travel\n  mm label 1234 --remove Travel"
    )]
    Label(LabelArgs),
    /// Mark conversations read or unread
    #[command(after_help = "Examples:\n  mm mark read 1234\n  mm mark unread 1234")]
    Mark(MarkArgs),
    /// Star conversations
    #[command(after_help = "Examples:\n  mm star 1234")]
    Star(Targets),
    /// Remove the star from conversations
    #[command(after_help = "Examples:\n  mm unstar 1234")]
    Unstar(Targets),
    /// Mute conversations: new replies skip the inbox
    #[command(after_help = "Examples:\n  mm mute 1234\n  mm unmute 1234")]
    Mute(Targets),
    /// Unmute conversations
    #[command(after_help = "Examples:\n  mm unmute 1234")]
    Unmute(Targets),
    /// Snooze conversations out of the inbox until a time
    #[command(after_help = "\
Times: 2h, 30m, in 3 days, tonight, tomorrow, monday 9am, next week,
weekend, 17:30, dec 24 6pm, 2026-12-24 18:00. A day alone means 8 AM.

Examples:
  mm snooze 1234 --until tomorrow
  mm snooze 1234 --until 'monday 9am'
  mm unsnooze 1234")]
    Snooze(SnoozeArgs),
    /// Bring snoozed conversations back now
    #[command(after_help = "Examples:\n  mm ls snoozed\n  mm unsnooze 1234")]
    Unsnooze(Targets),
    /// Delete messages forever, from the Trash or Junk
    #[command(after_help = "\
This can't be undone. It asks first in a terminal, and needs --force when
it can't ask.

Examples:
  mm delete 1234
  mm ls trash --plain | cut -f1 | mm delete - --force")]
    Delete(DeleteArgs),
    /// Undo the last change, or the one an undo id names
    #[command(after_help = "\
Every change prints an undo id (u12). mm keeps the last 20.

Examples:
  mm undo
  mm undo u12
  mm undo --list")]
    Undo(UndoArgs),

    /// Leave the mailing list a message came from
    #[command(after_help = "Examples:\n  mm unsubscribe 1234")]
    Unsubscribe(OneMessage),
    /// Answer a calendar invitation
    #[command(after_help = "Examples:\n  mm rsvp 1234 accept\n  mm rsvp 1234 decline")]
    Rsvp(RsvpArgs),

    /// Write and send a message
    #[command(
        visible_alias = "compose",
        after_help = "\
Without --body, mm opens your editor in a terminal. Sending waits out Undo
Send with a countdown that Ctrl-C cancels; --now skips it, --at sends later.

Examples:
  mm send --to ann@example.com --subject 'Lunch?' --body 'Noon at the usual?'
  echo 'Report attached.' | mm send --to boss@example.com -s Report --body - --attach report.pdf
  mm send --to ann@example.com -s Later --body Hi --at 'tomorrow 9am'
  mm send --to ann@example.com -s Draft --body WIP --draft"
    )]
    Send(SendArgs),
    /// Reply to the sender of a message
    #[command(after_help = "\
Examples:
  mm reply 1234 --body 'Thanks, will do.'
  mm reply 1234                    Write it in your editor")]
    Reply(ReplyArgs),
    /// Reply to everyone on a message
    #[command(
        name = "reply-all",
        after_help = "Examples:\n  mm reply-all 1234 --body 'Works for me.'"
    )]
    ReplyAll(ReplyArgs),
    /// Forward a message, with its attachments
    #[command(after_help = "Examples:\n  mm forward 1234 --to ann@example.com --body 'FYI'")]
    Forward(ForwardArgs),

    /// List, edit, send and discard drafts
    #[command(after_help = "\
Examples:
  mm drafts
  mm drafts edit 7
  mm drafts send 7
  mm drafts discard 7")]
    Drafts {
        #[command(subcommand)]
        command: Option<DraftsCommand>,
    },
    /// List messages waiting to go, and cancel or retry them
    #[command(after_help = "\
Examples:
  mm outbox
  mm outbox cancel 12     Take it back; its draft is kept
  mm outbox retry 12")]
    Outbox {
        #[command(subcommand)]
        command: Option<OutboxCommand>,
    },
    /// List and change the rules that sort new mail
    #[command(after_help = "\
Rules are JSON, the same rules.json the app's Settings edit. They can also
live in config.lua as `rules = { ... }` and be imported with --config.

Examples:
  mm rules
  mm rules export > rules.json
  mm rules import rules.json
  mm rules edit")]
    Rules {
        #[command(subcommand)]
        command: Option<RulesCommand>,
    },

    /// Fetch new mail and send what's queued
    #[command(after_help = "Examples:\n  mm sync\n  mm sync --account work --timeout 600")]
    Sync,

    /// Find, check, write and edit config.lua
    #[command(after_help = "\
Examples:
  mm config init     Write a commented starter file
  mm config edit
  mm config check
  mm config path")]
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },

    /// Serve the MCP server on stdio, for agents
    #[command(after_help = "Examples:\n  mm mcp\n  mm mcp --profile core")]
    Mcp {
        /// Which tools to offer: core, or all (with mailboxes, rules and retries)
        #[arg(long, value_enum, default_value_t = McpProfile::All)]
        profile: McpProfile,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpProfile {
    Core,
    All,
}

#[derive(Debug, Subcommand)]
pub enum AccountsCommand {
    /// List accounts (the default)
    List,
    /// Add an account; asks for what it needs in a terminal
    Add(AddAccountArgs),
    /// Remove an account and its mail from this computer; the server keeps it
    Remove {
        /// The account's id, address, label or alias
        account: String,
        /// Don't ask first
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PresetArg {
    Icloud,
    /// Gmail's API, signing in with Google in the browser
    Gmail,
    /// Gmail over IMAP, with an app password
    GmailImap,
    Outlook,
    Yahoo,
    Fastmail,
    /// Proton Mail Bridge on this computer: IMAP 127.0.0.1:1143, SMTP 127.0.0.1:1025
    Proton,
    /// Experimental: Proton's API directly, without Bridge (Bridge stays recommended)
    ProtonApi,
    /// Your own IMAP and SMTP servers (--imap and --smtp)
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SecurityArg {
    Tls,
    Starttls,
    Plain,
}

#[derive(Debug, Args)]
#[command(after_help = "\
Presets fill in the servers; without one it's guessed from the address.
Passwords go to the system keychain. mm never takes one as a flag: it asks,
or reads it from stdin with --password-stdin.

Examples:
  mm accounts add jo@icloud.com
  mm accounts add jo@proton.me --preset proton
  mm accounts add jo@proton.me --preset proton-api --totp 123456
  mm accounts add jo@example.com --imap mail.example.com --smtp mail.example.com:587
  pass show mail | mm accounts add jo@fastmail.com --password-stdin")]
pub struct AddAccountArgs {
    /// The address
    pub email: Option<String>,
    /// The provider [default: guessed from the address]
    #[arg(long, value_enum)]
    pub preset: Option<PresetArg>,
    /// Your name, as people see it
    #[arg(long)]
    pub name: Option<String>,
    /// What the account is called here [default: the provider's name]
    #[arg(long)]
    pub label: Option<String>,
    /// IMAP server, as HOST or HOST:PORT
    #[arg(long, value_name = "HOST[:PORT]")]
    pub imap: Option<String>,
    /// SMTP server, as HOST or HOST:PORT
    #[arg(long, value_name = "HOST[:PORT]")]
    pub smtp: Option<String>,
    /// How the IMAP connection is protected [default: tls, or starttls on 143]
    #[arg(long, value_enum)]
    pub imap_security: Option<SecurityArg>,
    /// How the SMTP connection is protected [default: tls on 465, else starttls]
    #[arg(long, value_enum)]
    pub smtp_security: Option<SecurityArg>,
    /// The user name to sign in with, when it isn't the address
    #[arg(long)]
    pub login: Option<String>,
    /// A JMAP session URL, for a JMAP server other than Fastmail
    #[arg(long, value_name = "URL", conflicts_with_all = ["imap", "smtp"])]
    pub jmap: Option<String>,
    /// Read the password from stdin. With --preset proton-api, a second line
    /// is the mailbox password, for an account with two passwords.
    #[arg(long)]
    pub password_stdin: bool,
    /// With --preset proton-api: the code from your authenticator app
    #[arg(long, value_name = "CODE")]
    pub totp: Option<String>,
    /// With --preset proton-api: the human check's link, once you've done it
    /// in a browser
    #[arg(long, value_name = "URL")]
    pub verified: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum MailboxesCommand {
    /// List mailboxes with unread counts (the default)
    List,
    /// Create a mailbox or label
    Create {
        /// Its name; use / to nest: Work/Receipts
        name: String,
    },
    /// Rename a mailbox
    Rename {
        /// The mailbox's name, path or id
        mailbox: String,
        /// Its new name
        name: String,
    },
    /// Delete a mailbox; on most servers, the mail only it holds goes too
    Delete {
        /// The mailbox's name, path or id
        mailbox: String,
        /// Don't ask first
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Where to look [default: inbox]
    pub place: Option<String>,
    /// Only unread
    #[arg(short, long)]
    pub unread: bool,
    /// Only starred
    #[arg(long)]
    pub starred: bool,
    #[command(flatten)]
    pub page: Page,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// The query
    #[arg(required = true, num_args = 1.., value_name = "QUERY")]
    pub query: Vec<String>,
    #[command(flatten)]
    pub page: Page,
}

#[derive(Debug, Args)]
pub struct Page {
    /// How many rows [default: 25, or cli.page_size]
    #[arg(short = 'n', long, value_name = "N")]
    pub limit: Option<usize>,
    /// Start after this row: the cursor of the last row of the page before
    #[arg(long, value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// One row per message, not per conversation
    #[arg(long)]
    pub messages: bool,
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// The message's id
    pub id: String,
    /// The whole conversation, oldest first
    #[arg(short, long)]
    pub thread: bool,
    /// The sanitized HTML instead of text
    #[arg(long, conflicts_with_all = ["raw", "headers"])]
    pub html: bool,
    /// With --html: keep remote images and styles, which tell the sender you read it
    #[arg(long, requires = "html")]
    pub remote: bool,
    /// The message exactly as it arrived (RFC 822)
    #[arg(long, conflicts_with_all = ["headers", "thread"])]
    pub raw: bool,
    /// Every header, as it arrived
    #[arg(long, conflicts_with = "thread")]
    pub headers: bool,
    /// Mark it read, as opening it in the app does
    #[arg(short, long)]
    pub mark_read: bool,
}

#[derive(Debug, Subcommand)]
pub enum AttachmentsCommand {
    /// List a message's attachments
    List {
        /// The message's id
        id: String,
        /// Include images shown inside the message
        #[arg(long)]
        inline: bool,
    },
    /// Save attachments into a folder, never over another file
    Save {
        /// The message's id
        id: String,
        /// Only these, by the number `mm attachments list` shows
        #[arg(short, long = "index", value_name = "N")]
        index: Vec<usize>,
        /// Where to save them [default: the current folder]
        #[arg(short, long, value_name = "DIR")]
        dir: Option<std::path::PathBuf>,
        /// Include images shown inside the message
        #[arg(long)]
        inline: bool,
    },
}

#[derive(Debug, Args)]
pub struct Targets {
    /// Message ids, from `mm ls` or `mm search`; - reads them from stdin
    #[arg(required = true, value_name = "ID")]
    pub ids: Vec<String>,
}

#[derive(Debug, Args)]
pub struct OneMessage {
    /// The message's id
    pub id: String,
}

#[derive(Debug, Args)]
pub struct JunkArgs {
    #[command(flatten)]
    pub targets: Targets,
    /// Not junk: back to the inbox
    #[arg(long)]
    pub not: bool,
}

#[derive(Debug, Args)]
pub struct MoveArgs {
    #[command(flatten)]
    pub targets: Targets,
    /// The mailbox: a name, path, role (archive, trash…) or id
    #[arg(long, value_name = "MAILBOX", required = true)]
    pub to: String,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("change").required(true).args(["add", "remove"])))]
pub struct LabelArgs {
    #[command(flatten)]
    pub targets: Targets,
    /// The label to add
    #[arg(long, value_name = "LABEL")]
    pub add: Option<String>,
    /// The label to remove
    #[arg(long, value_name = "LABEL")]
    pub remove: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReadState {
    Read,
    Unread,
}

#[derive(Debug, Args)]
pub struct MarkArgs {
    /// read or unread
    #[arg(value_enum)]
    pub state: ReadState,
    #[command(flatten)]
    pub targets: Targets,
}

#[derive(Debug, Args)]
pub struct SnoozeArgs {
    #[command(flatten)]
    pub targets: Targets,
    /// When it comes back: 2h, tomorrow, monday 9am, next week…
    #[arg(long, value_name = "TIME", required = true)]
    pub until: String,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    #[command(flatten)]
    pub targets: Targets,
    /// Don't ask first
    #[arg(short, long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct UndoArgs {
    /// The undo id a change printed [default: the last]
    pub id: Option<String>,
    /// List what can be undone
    #[arg(long, conflicts_with = "id")]
    pub list: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RsvpAnswer {
    Accept,
    #[value(alias = "tentative")]
    Maybe,
    Decline,
}

#[derive(Debug, Args)]
pub struct RsvpArgs {
    /// The invitation's id
    pub id: String,
    #[arg(value_enum)]
    pub answer: RsvpAnswer,
}

/// What every way of writing shares.
#[derive(Debug, Args, Default)]
pub struct Writing {
    /// The text; - reads it from stdin. Without it, your editor opens
    #[arg(short, long, value_name = "TEXT")]
    pub body: Option<String>,
    /// Attach a file; repeat for more
    #[arg(long, value_name = "FILE")]
    pub attach: Vec<std::path::PathBuf>,
    /// Send at this time instead: tomorrow 9am, 2h, monday…
    #[arg(long, value_name = "TIME", conflicts_with_all = ["now", "draft"])]
    pub at: Option<String>,
    /// Skip the Undo Send countdown
    #[arg(long, conflicts_with = "draft")]
    pub now: bool,
    /// Save it as a draft instead of sending
    #[arg(long)]
    pub draft: bool,
    /// Sign with your OpenPGP key
    #[arg(long)]
    pub sign: bool,
    /// Encrypt to every recipient's OpenPGP key
    #[arg(long)]
    pub encrypt: bool,
}

#[derive(Debug, Args, Default)]
pub struct People {
    /// Recipients; repeat or separate with commas
    #[arg(long, value_name = "ADDRESS")]
    pub to: Vec<String>,
    /// Copy to
    #[arg(long, value_name = "ADDRESS")]
    pub cc: Vec<String>,
    /// Blind copy to
    #[arg(long, value_name = "ADDRESS")]
    pub bcc: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SendArgs {
    #[command(flatten)]
    pub people: People,
    /// The subject
    #[arg(short, long)]
    pub subject: Option<String>,
    /// Send as this address or account [default: the first account]
    #[arg(long, value_name = "ADDRESS")]
    pub from: Option<String>,
    #[command(flatten)]
    pub writing: Writing,
}

#[derive(Debug, Args)]
pub struct ReplyArgs {
    /// The message to answer
    pub id: String,
    /// Reply to everyone on it
    #[arg(long)]
    pub all: bool,
    #[command(flatten)]
    pub people: People,
    #[command(flatten)]
    pub writing: Writing,
}

#[derive(Debug, Args)]
pub struct ForwardArgs {
    /// The message to forward
    pub id: String,
    #[command(flatten)]
    pub people: People,
    #[command(flatten)]
    pub writing: Writing,
}

#[derive(Debug, Subcommand)]
pub enum DraftsCommand {
    /// List drafts (the default)
    List,
    /// Show a draft
    Show { id: i64 },
    /// Edit a draft in your editor
    Edit { id: i64 },
    /// Send a draft
    Send {
        id: i64,
        /// Send at this time instead
        #[arg(long, value_name = "TIME", conflicts_with = "now")]
        at: Option<String>,
        /// Skip the Undo Send countdown
        #[arg(long)]
        now: bool,
    },
    /// Throw a draft away
    Discard {
        id: i64,
        /// Don't ask first
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum OutboxCommand {
    /// List what's waiting to go (the default)
    List,
    /// Take a message back before it goes; its draft is kept
    Cancel { id: i64 },
    /// Try a failed message again now
    Retry { id: i64 },
}

#[derive(Debug, Subcommand)]
pub enum RulesCommand {
    /// List rules (the default)
    List,
    /// Print the rules as JSON
    Export,
    /// Replace the rules with a JSON file (- for stdin), or config.lua's
    Import {
        /// A JSON array of rules, as `mm rules export` prints
        #[arg(required_unless_present = "config", conflicts_with = "config")]
        file: Option<String>,
        /// Take `rules` from config.lua
        #[arg(long)]
        config: bool,
    },
    /// Edit the rules as JSON in your editor
    Edit,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print where config.lua is
    Path,
    /// Write a commented starter config.lua
    Init {
        /// Replace the one that's there
        #[arg(long)]
        force: bool,
    },
    /// Check config.lua for mistakes
    Check,
    /// Open config.lua in your editor, then check it
    Edit,
    /// Print the config in effect, defaults included
    Show,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("mm").chain(args.iter().copied()))
    }

    #[test]
    fn the_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn global_flags_go_anywhere() {
        let cli = parse(&["ls", "--json", "--unread", "-n", "5", "--account", "work"]).unwrap();
        assert!(cli.global.json);
        assert_eq!(cli.global.account.as_deref(), Some("work"));
        let Command::Ls(args) = cli.command else {
            panic!("not ls");
        };
        assert!(args.unread);
        assert_eq!(args.page.limit, Some(5));
        assert!(parse(&["--json", "--plain", "ls"]).is_err());
    }

    #[test]
    fn actions_need_ids() {
        assert!(parse(&["archive"]).is_err());
        assert!(parse(&["archive", "1", "2", "-"]).is_ok());
        assert!(parse(&["move", "1"]).is_err());
        assert!(parse(&["move", "1", "--to", "Receipts"]).is_ok());
        assert!(parse(&["label", "1"]).is_err());
        assert!(parse(&["snooze", "1", "--until", "tomorrow"]).is_ok());
        assert!(parse(&["mark", "read", "1"]).is_ok());
        assert!(parse(&["mark", "seen", "1"]).is_err());
    }

    #[test]
    fn sending_flags_exclude_each_other() {
        assert!(parse(&["send", "--to", "a@b.c", "--now", "--at", "2h"]).is_err());
        assert!(parse(&["send", "--to", "a@b.c", "--draft", "--now"]).is_err());
        let cli = parse(&[
            "compose", "--to", "a@b.c", "--to", "d@e.f", "-s", "Hi", "-b", "-",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("not send");
        };
        assert_eq!(args.people.to, ["a@b.c", "d@e.f"]);
        assert_eq!(args.writing.body.as_deref(), Some("-"));
        assert!(parse(&["show", "1", "--remote"]).is_err());
        assert!(parse(&["rules", "import"]).is_err());
        assert!(parse(&["rules", "import", "--config"]).is_ok());
    }
}
