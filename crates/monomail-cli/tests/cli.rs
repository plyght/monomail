//! `mm` end to end: the real binary, against a support folder in a temp
//! directory filled with made-up mail, always `--offline`, so nothing ever
//! reaches a server or the user's own mail.

use monomail_core::accounts::{Account, Accounts, Auth, Protocol, Security, Server};
use monomail_core::model::{AccountId, Flags, MailboxId, Role};
use monomail_core::store::{Incoming, RemoteMailbox, Store};
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

struct Fixture {
    dir: tempfile::TempDir,
    ann: i64,
    bob_reply: i64,
    news: i64,
    files: i64,
    trashed: i64,
    sneaky: i64,
}

fn message(
    id: &str,
    subject: &str,
    from: &str,
    date: &str,
    reply_to: Option<&str>,
    body: &str,
) -> Vec<u8> {
    let mut out = format!(
        "From: {from}\r\nTo: Me <me@example.com>\r\nSubject: {subject}\r\nDate: {date}\r\nMessage-ID: <{id}>\r\n"
    );
    if let Some(parent) = reply_to {
        out.push_str(&format!(
            "In-Reply-To: <{parent}>\r\nReferences: <{parent}>\r\n"
        ));
    }
    out.push_str(&format!("\r\n{body}\r\n"));
    out.into_bytes()
}

fn incoming(remote: &str, raw: Vec<u8>, mailbox: MailboxId, seen: bool) -> Incoming {
    Incoming {
        remote: remote.into(),
        raw,
        complete: true,
        flags: Flags {
            seen,
            ..Flags::default()
        },
        mailboxes: vec![(mailbox, Some(remote.parse().unwrap_or(1)))],
        ..Incoming::default()
    }
}

/// A support folder with one IMAP account and a few made-up messages.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let account = AccountId("me".into());
    Accounts::at(dir.path().join("accounts.json"))
        .save(Account {
            id: account.clone(),
            label: "Example".into(),
            name: "Me".into(),
            email: "me@example.com".into(),
            aliases: vec![],
            protocol: Protocol::Imap {
                imap: Server::new("imap.example.invalid", 993, Security::Tls),
                smtp: Server::new("smtp.example.invalid", 587, Security::StartTls),
                login: None,
            },
            auth: Auth::Password,
            color: None,
            signature: None,
            keep_days: None,
        })
        .unwrap();
    let store = Store::open(&dir.path().join("mail.sqlite")).unwrap();
    let boxes: Vec<RemoteMailbox> = [
        ("INBOX", Role::Inbox),
        ("Sent", Role::Sent),
        ("Archive", Role::Archive),
        ("Junk", Role::Junk),
        ("Trash", Role::Trash),
        ("Receipts", Role::Custom),
    ]
    .into_iter()
    .map(|(name, role)| RemoteMailbox {
        remote: name.into(),
        name: name.into(),
        path: name.into(),
        role,
        is_label: false,
        color: None,
    })
    .collect();
    let boxes = store.set_mailboxes(&account, &boxes).unwrap();
    let id_of = |role: Role| boxes.iter().find(|b| b.role == role).unwrap().id;
    let (inbox, trash) = (id_of(Role::Inbox), id_of(Role::Trash));

    let ann = store
        .upsert(
            &account,
            &incoming(
                "1",
                message(
                    "plan@x",
                    "Quarterly plan",
                    "Ann Smith <ann@example.org>",
                    "Mon, 7 Dec 2026 09:00:00 +0000",
                    None,
                    "Shall we meet on Thursday?",
                ),
                inbox,
                true,
            ),
        )
        .unwrap();
    let bob_reply = store
        .upsert(
            &account,
            &incoming(
                "2",
                message(
                    "re-plan@x",
                    "Re: Quarterly plan",
                    "Bob <bob@example.org>",
                    "Mon, 7 Dec 2026 11:00:00 +0000",
                    Some("plan@x"),
                    "Thursday works.\r\n\r\n> Shall we meet on Thursday?",
                ),
                inbox,
                false,
            ),
        )
        .unwrap();
    let news_raw = "From: News <news@list.example.org>\r\nTo: me@example.com\r\nSubject: Weekly news\r\nDate: Tue, 8 Dec 2026 08:00:00 +0000\r\nMessage-ID: <news@x>\r\nList-Unsubscribe: <mailto:leave@list.example.org?subject=unsubscribe>\r\nContent-Type: text/html\r\n\r\n<p>Hello <b>reader</b><img src=\"https://tracker.example.org/a.png\"></p>\r\n";
    let news = store
        .upsert(
            &account,
            &incoming("3", news_raw.as_bytes().to_vec(), inbox, false),
        )
        .unwrap();
    let files_raw = "From: Carol <carol@example.org>\r\nTo: me@example.com\r\nSubject: The report\r\nDate: Tue, 8 Dec 2026 10:00:00 +0000\r\nMessage-ID: <files@x>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nHere it is.\r\n--b\r\nContent-Type: application/pdf; name=\"report.pdf\"\r\nContent-Disposition: attachment; filename=\"report.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQKJSVFT0YK\r\n--b--\r\n";
    let files = store
        .upsert(
            &account,
            &incoming("4", files_raw.as_bytes().to_vec(), inbox, true),
        )
        .unwrap();
    let trashed = store
        .upsert(
            &account,
            &incoming(
                "5",
                message(
                    "old@x",
                    "Old thing",
                    "Dan <dan@example.org>",
                    "Mon, 1 Dec 2026 09:00:00 +0000",
                    None,
                    "Bye",
                ),
                trash,
                true,
            ),
        )
        .unwrap();
    let sneaky = store
        .upsert(
            &account,
            &incoming(
                "6",
                message(
                    "sneaky@x",
                    "Hi\u{1b}[2J there",
                    "Eve <eve@example.org>",
                    "Wed, 9 Dec 2026 07:00:00 +0000",
                    None,
                    "Body with \u{1b}]0;title\u{7} escape",
                ),
                inbox,
                true,
            ),
        )
        .unwrap();
    Fixture {
        dir,
        ann,
        bob_reply,
        news,
        files,
        trashed,
        sneaky,
    }
}

impl Fixture {
    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn mm(&self, args: &[&str]) -> Output {
        self.mm_with_input(args, None)
    }

    fn mm_with_input(&self, args: &[&str], input: Option<&str>) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_mm"))
            .arg("--offline")
            .args(args)
            .env("MONOMAIL_SUPPORT_DIR", self.path())
            .env("MONOMAIL_CONFIG", self.path().join("config.lua"))
            .env("NO_COLOR", "1")
            .env_remove("EDITOR")
            .env_remove("VISUAL")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    }

    /// Runs `mm`, expects success, and returns stdout.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.mm(args);
        assert!(
            out.status.success(),
            "mm {args:?} failed with {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json_lines(&self, args: &[&str]) -> Vec<Value> {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        self.ok(&all)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
            .collect()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut lines = self.json_lines(args);
        assert_eq!(lines.len(), 1, "{lines:?}");
        lines.remove(0)
    }
}

fn ids(rows: &[Value]) -> Vec<i64> {
    rows.iter().map(|r| r["id"].as_i64().unwrap()).collect()
}

#[test]
fn lists_the_inbox_by_conversation_newest_first() {
    let f = fixture();
    let rows = f.json_lines(&["ls"]);
    assert_eq!(ids(&rows), [f.sneaky, f.files, f.news, f.bob_reply]);
    let plan = &rows[3];
    assert_eq!(plan["thread_count"], 2);
    assert_eq!(plan["unread"], true);
    assert_eq!(plan["from"]["email"], "bob@example.org");
    assert_eq!(plan["mailbox"], "Inbox");
    assert!(plan["cursor"].as_str().unwrap().contains('.'));

    let unread = f.json_lines(&["ls", "--unread"]);
    assert_eq!(ids(&unread), [f.news, f.bob_reply]);

    let messages = f.json_lines(&["ls", "--messages"]);
    assert!(ids(&messages).contains(&f.ann));
    assert!(
        f.json_lines(&["ls", "trash"])
            .iter()
            .any(|r| r["id"] == f.trashed)
    );
}

#[test]
fn pages_with_the_last_rows_cursor() {
    let f = fixture();
    let first = f.json_lines(&["ls", "--limit", "2"]);
    assert_eq!(first.len(), 2);
    let cursor = first[1]["cursor"].as_str().unwrap().to_string();
    let second = f.json_lines(&["ls", "--limit", "2", "--cursor", &cursor]);
    assert_eq!(ids(&second), [f.news, f.bob_reply]);
    // Plain output says how to get the next page, on stderr.
    let out = f.mm(&["ls", "--limit", "2"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--cursor"));
    assert_eq!(f.mm(&["ls", "--cursor", "nonsense"]).status.code(), Some(2));
}

#[test]
fn plain_output_is_tab_separated_and_clean() {
    let f = fixture();
    let out = f.ok(&["ls"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 4);
    let cells: Vec<&str> = lines[3].split('\t').collect();
    assert_eq!(cells[0], f.bob_reply.to_string());
    assert_eq!(cells[3], "bob@example.org");
    assert_eq!(cells[4], "Re: Quarterly plan");
    assert_eq!(cells[5], "unread");
    // The escape sequence in a subject never reaches the terminal.
    assert!(!out.contains('\u{1b}'), "{out:?}");
    let shown = f.ok(&["show", &f.sneaky.to_string()]);
    assert!(
        !shown.contains('\u{1b}') && !shown.contains('\u{7}'),
        "{shown:?}"
    );
}

#[test]
fn searches_with_the_apps_language() {
    let f = fixture();
    assert_eq!(ids(&f.json_lines(&["search", "from:carol"])), [f.files]);
    assert_eq!(ids(&f.json_lines(&["search", "has:attachment"])), [f.files]);
    assert_eq!(ids(&f.json_lines(&["search", "thursday"])), [f.bob_reply]);
    assert_eq!(ids(&f.json_lines(&["search", "in:trash"])), [f.trashed]);
    assert!(f.json_lines(&["search", "nothing-matches-this"]).is_empty());
}

#[test]
fn shows_a_message_and_its_conversation() {
    let f = fixture();
    let m = f.json(&["show", &f.ann.to_string()]);
    assert_eq!(m["subject"], "Quarterly plan");
    assert_eq!(
        m["text"].as_str().unwrap().trim(),
        "Shall we meet on Thursday?"
    );
    assert_eq!(m["message_id"], "plan@x");

    let thread = f.json(&["show", &f.ann.to_string(), "--thread"]);
    let messages = thread["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["id"], f.bob_reply);

    let text = f.ok(&["show", &f.bob_reply.to_string(), "--thread"]);
    assert!(
        text.contains("2 messages") && text.contains("Thursday works."),
        "{text}"
    );

    let news = f.json(&["show", &f.news.to_string(), "--html"]);
    assert_eq!(news["remote_blocked"], 1);
    assert_eq!(news["unsubscribe"]["kind"], "mail");
    assert!(news["text"].as_str().unwrap().contains("Hello reader"));
    let headers = f.ok(&["show", &f.news.to_string(), "--headers"]);
    assert!(headers.starts_with("From: News") && !headers.contains("<p>"));
    let raw = f.ok(&["show", &f.news.to_string(), "--raw"]);
    assert!(raw.contains("<p>Hello"));
}

#[test]
fn saves_attachments_without_overwriting() {
    let f = fixture();
    let list = f.json_lines(&["attachments", "list", &f.files.to_string()]);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["name"], "report.pdf");
    let index = list[0]["index"].to_string();
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().to_str().unwrap();
    let first = f.json(&["attachments", "save", &f.files.to_string(), "--dir", dir]);
    let second = f.json(&[
        "attachments",
        "save",
        &f.files.to_string(),
        "--dir",
        dir,
        "--index",
        &index,
    ]);
    assert!(first["path"].as_str().unwrap().ends_with("report.pdf"));
    assert!(second["path"].as_str().unwrap().ends_with("report 2.pdf"));
    assert!(
        std::fs::read(out.path().join("report.pdf"))
            .unwrap()
            .starts_with(b"%PDF")
    );
    assert_eq!(
        f.mm(&[
            "attachments",
            "save",
            &f.files.to_string(),
            "--index",
            "99",
            "--dir",
            dir
        ])
        .status
        .code(),
        Some(3)
    );
}

#[test]
fn archives_and_undoes_across_runs() {
    let f = fixture();
    let done = f.json(&["archive", &f.files.to_string()]);
    assert_eq!(done["action"], "archive");
    assert_eq!(done["message"], "Archived 1 conversation");
    assert_eq!(done["synced"], false);
    let undo_id = done["undo_id"].as_str().unwrap().to_string();
    assert!(!ids(&f.json_lines(&["ls"])).contains(&f.files));
    assert!(ids(&f.json_lines(&["ls", "archive"])).contains(&f.files));

    let undos = f.json_lines(&["undo", "--list"]);
    assert_eq!(undos[0]["undo_id"], undo_id.as_str());
    let undone = f.json(&["undo"]);
    assert_eq!(undone["undone"], undo_id.as_str());
    assert!(ids(&f.json_lines(&["ls"])).contains(&f.files));
    assert_eq!(f.mm(&["undo"]).status.code(), Some(3));
}

#[test]
fn triages_with_ids_from_stdin() {
    let f = fixture();
    let plain = f.ok(&["ls", "--unread"]);
    let out = f.mm_with_input(&["--json", "mark", "read", "-"], Some(&plain));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(f.json_lines(&["ls", "--unread"]).is_empty());

    let json = f.ok(&["--json", "ls"]);
    let out = f.mm_with_input(&["star", "-"], Some(&json));
    assert!(out.status.success());
    assert_eq!(f.json_lines(&["ls", "starred"]).len(), 4);

    f.json(&["move", &f.files.to_string(), "--to", "Receipts"]);
    assert_eq!(ids(&f.json_lines(&["ls", "Receipts"])), [f.files]);

    f.json(&["snooze", &f.news.to_string(), "--until", "tomorrow"]);
    assert!(!ids(&f.json_lines(&["ls"])).contains(&f.news));
    let snoozed = f.json_lines(&["ls", "snoozed"]);
    assert!(snoozed[0]["snoozed_until"].is_string());
    f.json(&["unsnooze", &f.news.to_string()]);
    assert!(ids(&f.json_lines(&["ls"])).contains(&f.news));

    assert_eq!(f.mm(&["archive", "123456"]).status.code(), Some(3));
    assert_eq!(
        f.mm(&["snooze", "1", "--until", "someday"]).status.code(),
        Some(2)
    );
}

#[test]
fn deleting_forever_needs_force_without_a_terminal() {
    let f = fixture();
    let id = f.trashed.to_string();
    let out = f.mm(&["delete", &id]);
    assert_eq!(out.status.code(), Some(7));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--force"));
    assert!(ids(&f.json_lines(&["ls", "trash"])).contains(&f.trashed));
    f.json(&["delete", &id, "--force"]);
    assert!(!ids(&f.json_lines(&["ls", "trash"])).contains(&f.trashed));
}

#[test]
fn sends_through_the_outbox_and_takes_it_back() {
    let f = fixture();
    let sent = f.json(&[
        "send",
        "--to",
        "ann@example.org",
        "--subject",
        "Lunch",
        "--body",
        "Noon?",
    ]);
    assert_eq!(sent["status"], "queued");
    assert_eq!(sent["to"][0], "ann@example.org");
    let outbox = f.json_lines(&["outbox"]);
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0]["state"], "waiting");
    let out_id = sent["outbox_id"].to_string();
    let cancelled = f.json(&["outbox", "cancel", &out_id]);
    let draft = cancelled["draft"].to_string();
    assert!(f.json_lines(&["outbox"]).is_empty());
    let drafts = f.json_lines(&["drafts"]);
    assert_eq!(drafts[0]["subject"], "Lunch");
    assert_eq!(drafts[0]["body"], "Noon?");
    assert_eq!(f.mm(&["drafts", "discard", &draft]).status.code(), Some(7));
    f.json(&["drafts", "discard", &draft, "--force"]);
    assert!(f.json_lines(&["drafts"]).is_empty());
}

#[test]
fn reads_the_body_from_stdin_and_attaches_files() {
    let f = fixture();
    let file = f.path().join("notes.txt");
    std::fs::write(&file, "notes").unwrap();
    let out = f.mm_with_input(
        &[
            "--json",
            "send",
            "--to",
            "ann@example.org",
            "-s",
            "Notes",
            "--body",
            "-",
            "--attach",
            file.to_str().unwrap(),
            "--draft",
        ],
        Some("See the notes.\n"),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let draft: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(draft["body"], "See the notes.");
    assert_eq!(draft["attachments"][0]["name"], "notes.txt");
}

#[test]
fn refuses_to_send_without_a_body_or_a_recipient() {
    let f = fixture();
    let out = f.mm(&["send", "--to", "ann@example.org", "-s", "Hi"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--body"));
    assert_eq!(
        f.mm(&["send", "-s", "Hi", "--body", "x"]).status.code(),
        Some(2)
    );
    assert_eq!(
        f.mm(&["send", "--to", "not-an-address", "--body", "x"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn replies_and_forwards_as_drafts() {
    let f = fixture();
    let reply = f.json(&["reply", &f.ann.to_string(), "--body", "Yes.", "--draft"]);
    assert_eq!(reply["subject"], "Re: Quarterly plan");
    assert_eq!(reply["to"][0]["email"], "ann@example.org");
    assert_eq!(reply["kind"], "reply");
    assert!(reply["body"].as_str().unwrap().starts_with("Yes."));
    assert!(reply["body"].as_str().unwrap().contains("> Shall we meet"));

    let forward = f.json(&[
        "forward",
        &f.files.to_string(),
        "--to",
        "dan@example.org",
        "--body",
        "FYI",
        "--draft",
    ]);
    assert_eq!(forward["subject"], "Fwd: The report");
    assert_eq!(forward["attachments"][0]["name"], "report.pdf");
    let all = f.json(&[
        "reply-all",
        &f.bob_reply.to_string(),
        "--body",
        "Ok",
        "--draft",
    ]);
    assert_eq!(all["kind"], "reply_all");
}

#[test]
fn lists_accounts_and_mailboxes() {
    let f = fixture();
    let accounts = f.json_lines(&["accounts"]);
    assert_eq!(accounts[0]["id"], "me");
    assert_eq!(accounts[0]["protocol"], "IMAP");
    let boxes = f.json_lines(&["mailboxes"]);
    let inbox = boxes.iter().find(|b| b["role"] == "inbox").unwrap();
    assert_eq!(inbox["unread"], 2);
    assert_eq!(boxes[0]["role"], "inbox");
    assert_eq!(f.mm(&["ls", "--account", "nobody"]).status.code(), Some(3));
    assert_eq!(
        f.json_lines(&["ls", "--account", "me", "--limit", "1"])
            .len(),
        1
    );
    assert_eq!(
        f.mm(&["mailboxes", "delete", "Inbox", "--force"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        f.mm(&["mailboxes", "delete", "Receipts"]).status.code(),
        Some(7)
    );
}

#[test]
fn errors_are_short_and_json_for_agents() {
    let f = fixture();
    let out = f.mm(&["show", "999999"]);
    assert_eq!(out.status.code(), Some(3));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("error: "), "{err}");
    assert!(out.stdout.is_empty());
    let out = f.mm(&["--json", "show", "999999"]);
    let body: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(body["error"]["code"], "not_found");
    assert_eq!(body["error"]["exit"], 3);
    assert_eq!(f.mm(&["frobnicate"]).status.code(), Some(2));
    assert_eq!(f.mm(&["show", "abc"]).status.code(), Some(2));
}

#[test]
fn every_command_has_examples_in_its_help() {
    let f = fixture();
    let top = f.ok(&["--help"]);
    assert!(top.contains("Examples:"));
    for command in [
        "accounts",
        "mailboxes",
        "ls",
        "search",
        "show",
        "attachments",
        "archive",
        "trash",
        "junk",
        "move",
        "label",
        "mark",
        "star",
        "mute",
        "snooze",
        "delete",
        "undo",
        "unsubscribe",
        "rsvp",
        "send",
        "reply",
        "reply-all",
        "forward",
        "drafts",
        "outbox",
        "rules",
        "sync",
        "config",
        "mcp",
    ] {
        let help = f.ok(&[command, "--help"]);
        assert!(
            help.contains("Examples:"),
            "{command} --help has no examples"
        );
    }
}

#[test]
fn rules_import_and_list() {
    let f = fixture();
    let rules = r#"[{"name": "Receipts", "conditions": [{"field": "from", "test": "contains", "value": "shop"}], "then": [{"do": "move_to", "mailbox": "Receipts"}]}]"#;
    let out = f.mm_with_input(&["rules", "import", "-"], Some(rules));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let listed = f.json_lines(&["rules"]);
    assert_eq!(listed[0]["name"], "Receipts");
    let plain = f.ok(&["rules"]);
    assert!(
        plain.contains("from contains \"shop\"\tmove to Receipts"),
        "{plain}"
    );
    let out = f.mm_with_input(&["rules", "import", "-"], Some("{not json"));
    assert_eq!(out.status.code(), Some(2));

    std::fs::write(
        f.path().join("config.lua"),
        "return { rules = { { name = 'News', conditions = { { field = 'list', test = 'contains', value = 'news' } }, ['then'] = { { ['do'] = 'archive' } } } } }",
    )
    .unwrap();
    f.ok(&["rules", "import", "--config"]);
    assert_eq!(f.json_lines(&["rules"])[0]["name"], "News");
}

#[test]
fn config_is_written_checked_and_reported_by_line() {
    let f = fixture();
    let path = f.ok(&["config", "path"]);
    assert_eq!(path.trim(), f.path().join("config.lua").to_str().unwrap());
    f.ok(&["config", "check"]);
    f.ok(&["config", "init"]);
    assert_eq!(f.mm(&["config", "init"]).status.code(), Some(2));
    f.ok(&["config", "check"]);

    std::fs::write(
        f.path().join("config.lua"),
        "return {\n  cli = {\n    page_size = = 3,\n  },\n}\n",
    )
    .unwrap();
    let out = f.mm(&["config", "check"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("config.lua:3:"), "{err}");
    // Every other command refuses a broken config, and says how to fix it.
    let out = f.mm(&["ls"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("mm config check"));

    // The config's page size and format apply.
    std::fs::write(
        f.path().join("config.lua"),
        "return { cli = { page_size = 1, format = 'json' } }",
    )
    .unwrap();
    let out = f.ok(&["ls"]);
    assert_eq!(out.lines().count(), 1);
    assert!(out.starts_with('{'));
}

#[test]
fn aliases_from_the_config_name_accounts() {
    let f = fixture();
    std::fs::write(
        f.path().join("config.lua"),
        "return { aliases = { home = 'me@example.com' } }",
    )
    .unwrap();
    assert_eq!(f.json_lines(&["ls", "--account", "home"]).len(), 4);
    let draft = f.json(&[
        "send",
        "--from",
        "home",
        "--to",
        "a@example.org",
        "--body",
        "x",
        "--draft",
    ]);
    assert_eq!(draft["from"]["email"], "me@example.com");
}

#[test]
fn needs_the_server_for_what_cant_wait() {
    let f = fixture();
    let out = f.mm(&["sync"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--offline"));
    assert_eq!(
        f.mm(&["unsubscribe", &f.news.to_string()]).status.code(),
        Some(2)
    );
}

/// Fills `$MM_DEMO_DIR` with the made-up mail, to try `mm` by hand:
/// `MM_DEMO_DIR=/tmp/mm cargo test -p monomail-cli --test cli -- --ignored`,
/// then `MONOMAIL_SUPPORT_DIR=/tmp/mm mm --offline ls`.
#[test]
#[ignore]
fn demo_folder() {
    let Some(target) = std::env::var_os("MM_DEMO_DIR") else {
        return;
    };
    let f = fixture();
    std::fs::create_dir_all(&target).unwrap();
    for name in ["accounts.json", "mail.sqlite"] {
        std::fs::copy(f.path().join(name), Path::new(&target).join(name)).unwrap();
    }
}
