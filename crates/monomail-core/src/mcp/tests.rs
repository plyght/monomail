//! Drives `Server::handle` with JSON-RPC over an offline Mail and looks
//! only at the replies.

use super::contract::Profile;
use super::server::Server;
use super::tools::TOOLS;
use crate::accounts::{Account, Accounts, Auth, Protocol, Security, Server as Host};
use crate::model::{AccountId, MailboxId, MessageId, Role};
use crate::service::Mail;
use crate::store::tests::{boxes, incoming, raw};
use crate::store::{RemoteMailbox, Store};
use serde_json::{Value, json};
use std::sync::Arc;

struct Fixture {
    _dir: tempfile::TempDir,
    server: Server,
    inbox: MailboxId,
    /// "Plan" from Ann, and Bob's reply in the same conversation.
    plan: MessageId,
    reply: MessageId,
    /// An HTML-only newsletter with a remote image and an attachment.
    news: MessageId,
    next: i64,
}

const NEWS: &str = "From: News <news@example.com>\r\nTo: me@example.com\r\nSubject: News\r\n\
Message-ID: <n@x>\r\nDate: Mon, 1 Dec 2025 12:00:00 +0000\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/html\r\n\r\n\
<p>Hello <b>reader</b><img src=\"https://tracker.example.com/a.png\"></p>\r\n--b\r\n\
Content-Type: text/plain; name=\"notes.txt\"\r\nContent-Disposition: attachment; filename=\"notes.txt\"\r\n\r\n\
the notes\r\n--b--\r\n";

fn fixture(profile: Profile) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::memory().unwrap();
    let account = AccountId("me".into());
    let mut mailboxes = boxes();
    mailboxes.push(RemoteMailbox {
        remote: "Archive".into(),
        name: "Archive".into(),
        path: "Archive".into(),
        role: Role::Archive,
        is_label: false,
        color: None,
    });
    let inbox = store.set_mailboxes(&account, &mailboxes).unwrap()[0].id;
    let plan = store
        .upsert(
            &account,
            &incoming(
                "1",
                raw(
                    "m1@x",
                    "Plan",
                    "Ann <ann@x.org>",
                    "Mon, 1 Dec 2025 10:00:00 +0000",
                    None,
                    "first draft of the budget",
                ),
                inbox,
            ),
        )
        .unwrap();
    let reply = store
        .upsert(
            &account,
            &incoming(
                "2",
                raw(
                    "m2@x",
                    "Re: Plan",
                    "Bob <bob@y.org>",
                    "Mon, 1 Dec 2025 11:00:00 +0000",
                    Some("m1@x"),
                    "looks good",
                ),
                inbox,
            ),
        )
        .unwrap();
    let news = store
        .upsert(&account, &incoming("3", NEWS.as_bytes().to_vec(), inbox))
        .unwrap();
    Accounts::at(dir.path().join("accounts.json"))
        .save(Account {
            id: account,
            label: "Me".into(),
            name: "Me".into(),
            email: "me@example.com".into(),
            aliases: vec![],
            protocol: Protocol::Imap {
                imap: Host::new("imap.example.com", 993, Security::Tls),
                smtp: Host::new("smtp.example.com", 587, Security::StartTls),
                login: None,
            },
            auth: Auth::Password,
            color: None,
            signature: Some("Me".into()),
            keep_days: None,
        })
        .unwrap();
    let mail = Mail::offline(dir.path(), store);
    Fixture {
        server: Server::new(Arc::new(mail), profile),
        _dir: dir,
        inbox,
        plan,
        reply,
        news,
        next: 1,
    }
}

impl Fixture {
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        self.server
            .handle(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}))
            .unwrap()
    }

    /// A tool's result, which may be an error result.
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let reply = self.rpc("tools/call", json!({"name": tool, "arguments": arguments}));
        reply
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("{tool}: {reply}"))
    }

    /// A tool's structured result, which must have worked.
    fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let result = self.call(tool, arguments);
        assert_eq!(result["isError"], false, "{tool}: {result}");
        result["structuredContent"].clone()
    }

    fn ids(&mut self, arguments: Value) -> Vec<i64> {
        self.ok("search_mail", arguments)["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_i64().unwrap())
            .collect()
    }
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

#[test]
fn initialize_agrees_on_a_version_and_answers_pings() {
    let mut f = fixture(Profile::All);
    let init = f.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test"}}));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "monomail");
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("(error: code)")
    );
    let newer = f.rpc("initialize", json!({"protocolVersion": "2099-01-01"}));
    assert_eq!(newer["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(f.rpc("ping", json!({}))["result"], json!({}));
    assert_eq!(f.rpc("nope", json!({}))["error"]["code"], -32601);
    // A notification gets no reply.
    assert!(
        f.server
            .handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .is_none()
    );
}

#[test]
fn every_tool_is_listed_with_schemas_and_hints() {
    let mut f = fixture(Profile::All);
    let listed = f.rpc("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(listed.len(), TOOLS.len());
    let mut names: Vec<&str> = listed.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), TOOLS.len(), "names repeat");
    for tool in &listed {
        let name = &tool["name"];
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
        assert!(tool["inputSchema"]["properties"].is_object(), "{name}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        assert!(
            tool["outputSchema"]["properties"]["error"].is_object(),
            "{name}"
        );
        assert!(!tool["description"].as_str().unwrap().is_empty(), "{name}");
        for hint in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(tool["annotations"][hint].is_boolean(), "{name} {hint}");
        }
        assert!(
            !tool.to_string().contains("\"null\""),
            "{name} has a null type"
        );
    }
    let annotations =
        |name: &str| listed.iter().find(|t| t["name"] == name).unwrap()["annotations"].clone();
    assert_eq!(annotations("act")["destructiveHint"], false);
    assert_eq!(annotations("delete_messages")["destructiveHint"], true);
    assert_eq!(annotations("search_mail")["readOnlyHint"], true);

    let mut core = fixture(Profile::Core);
    let offered = core.rpc("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .len();
    assert!(offered < TOOLS.len());
    let refused = core.rpc(
        "tools/call",
        json!({"name": "save_rules", "arguments": {"rules": []}}),
    );
    assert_eq!(refused["error"]["code"], -32602);
}

#[test]
fn searches_in_the_search_fields_syntax() {
    let mut f = fixture(Profile::All);
    let (plan, reply, news) = (f.plan, f.reply, f.news);
    assert_eq!(
        f.ids(json!({"text": "from:bob", "threaded": false})),
        [reply]
    );
    assert_eq!(f.ids(json!({"text": "budget", "threaded": false})), [plan]);
    assert_eq!(
        f.ids(json!({"view": "inbox", "threaded": true})),
        [news, reply]
    );
    let inbox = f.inbox;
    assert_eq!(f.ids(json!({"mailbox": inbox, "threaded": false})).len(), 3);
    let page = f.ok(
        "search_mail",
        json!({"view": "inbox", "threaded": false, "limit": 2}),
    );
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);
    assert_eq!(page["next_offset"], 2);
    assert_eq!(
        f.ids(json!({"view": "inbox", "threaded": false, "limit": 2, "offset": 2})),
        [plan]
    );
    let found = f.call("search_mail", json!({"text": "from:bob"}));
    assert!(
        text(&found).contains("Bob <bob@y.org>: Re: Plan"),
        "{}",
        text(&found)
    );
    assert_eq!(
        found["structuredContent"]["messages"][0]["mailbox_name"],
        "INBOX"
    );
    assert_eq!(
        f.ids(json!({"text": "nothing-like-this"})),
        Vec::<i64>::new()
    );
}

#[test]
fn reads_messages_as_text_without_remote_content() {
    let mut f = fixture(Profile::All);
    let news = f.news;
    let read = f.call("read_message", json!({"message": news}));
    let message = &read["structuredContent"];
    assert_eq!(message["body_from"], "html");
    assert!(message["body"].as_str().unwrap().contains("Hello reader"));
    assert!(!read.to_string().contains("tracker.example.com"));
    assert_eq!(message["attachments"][0]["name"], "notes.txt");
    assert!(text(&read).contains("Attachment 1: notes.txt") || text(&read).contains("notes.txt"));

    let index = message["attachments"][0]["index"].clone();
    let folder = tempfile::tempdir().unwrap();
    let saved = f.ok(
        "get_attachment",
        json!({"message": news, "index": index, "folder": folder.path()}),
    );
    let path = saved["path"].as_str().unwrap();
    assert!(std::fs::read_to_string(path).unwrap().contains("the notes"));

    let plan = f.plan;
    let thread = f.ok("read_thread", json!({"message": plan}));
    let bodies: Vec<&str> = thread["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].contains("first draft") && bodies[1].contains("looks good"));
}

#[test]
fn acts_and_undoes_by_id() {
    let mut f = fixture(Profile::All);
    let plan = f.plan;
    let archived = f.ok("act", json!({"messages": [plan], "action": "archive"}));
    assert_eq!(archived["changed"], 2, "the whole conversation goes");
    let undo_id = archived["undo_id"].as_str().unwrap().to_string();
    assert_eq!(f.ids(json!({"view": "inbox", "threaded": false})).len(), 1);
    let starred = f.ok("act", json!({"messages": [plan], "action": "star"}));
    assert!(starred["undo_id"].is_string());

    let undone = f.ok("undo", json!({"undo_id": undo_id}));
    assert_eq!(undone["undone"], "Archived 2 messages");
    assert_eq!(f.ids(json!({"view": "inbox", "threaded": false})).len(), 3);
    let again = f.call("undo", json!({"undo_id": undo_id}));
    assert!(text(&again).ends_with("(error: not_found)"));
    // Without an id, the latest: the star.
    f.ok("undo", json!({}));
    assert_eq!(f.ids(json!({"text": "is:starred"})), Vec::<i64>::new());

    let refused = f.call("delete_messages", json!({"messages": [plan]}));
    assert_eq!(refused["isError"], true);
    assert_eq!(
        refused["structuredContent"]["error"]["code"],
        "invalid_argument"
    );
    f.ok("act", json!({"messages": [plan], "action": "trash"}));
    f.ok("delete_messages", json!({"messages": [plan]}));
    assert_eq!(
        f.call("read_message", json!({"message": plan}))["isError"],
        true
    );
}

#[test]
fn composes_sends_and_takes_back() {
    let mut f = fixture(Profile::All);
    let plan = f.plan;
    let drafted = f.ok(
        "compose_draft",
        json!({"kind": "reply", "message": plan, "body": "Sounds right."}),
    );
    let draft = drafted["id"].as_i64().unwrap();
    assert_eq!(drafted["draft"]["subject"], "Re: Plan");
    assert_eq!(drafted["draft"]["to"][0]["email"], "ann@x.org");
    let body = drafted["draft"]["body"].as_str().unwrap();
    assert!(body.starts_with("Sounds right.\n\n-- \nMe"), "{body}");
    assert!(body.contains("> first draft"));

    let updated = f.ok(
        "update_draft",
        json!({"draft": draft, "cc": ["Cy <cy@z.org>, dee@z.org"]}),
    );
    assert_eq!(updated["draft"]["cc"].as_array().unwrap().len(), 2);
    assert_eq!(
        f.ok("list_drafts", json!({}))["drafts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let queued = f.ok("send", json!({"draft": draft}));
    let outbox_id = queued["outbox_id"].as_i64().unwrap();
    let outbox = f.ok("list_outbox", json!({}));
    assert_eq!(outbox["messages"][0]["id"], outbox_id);
    assert_eq!(outbox["messages"][0]["state"], "waiting");

    let back = f.ok("cancel_send", json!({"outbox_id": outbox_id}));
    assert_eq!(back["id"], draft);
    assert_eq!(back["draft"]["subject"], "Re: Plan");
    assert!(
        f.ok("list_outbox", json!({}))["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let empty = f.ok("compose_draft", json!({"subject": "Hi"}));
    let refused = f.call("send", json!({"draft": empty["id"]}));
    assert!(
        text(&refused).ends_with("(error: invalid_argument)"),
        "{}",
        text(&refused)
    );
}

#[test]
fn bad_arguments_are_tool_errors_the_agent_can_read() {
    let mut f = fixture(Profile::All);
    let wrong = f.call("search_mail", json!({"limit": "many"}));
    assert_eq!(wrong["isError"], true);
    assert!(
        text(&wrong).ends_with("(error: invalid_argument)"),
        "{}",
        text(&wrong)
    );
    assert_eq!(
        wrong["structuredContent"]["error"]["code"],
        "invalid_argument"
    );
    let unknown = f.call("read_message", json!({"message": 1, "extra": true}));
    assert!(text(&unknown).ends_with("(error: invalid_argument)"));
    let missing = f.call("read_message", json!({"message": 9999}));
    assert!(
        text(&missing).ends_with("(error: not_found)"),
        "{}",
        text(&missing)
    );
    let plan = f.plan;
    let no_mailbox = f.call("act", json!({"messages": [plan], "action": "move"}));
    assert!(text(&no_mailbox).contains("need mailbox"));
    let bad_time = f.call(
        "act",
        json!({"messages": [plan], "action": "snooze", "until": "tomorrow"}),
    );
    assert!(text(&bad_time).contains("RFC 3339"));
}
