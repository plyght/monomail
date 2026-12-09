//! The protocol: JSON-RPC on stdin and stdout, one message a line.

use super::contract::Profile;
use super::session::Session;
use super::tools;
use crate::service::Mail;
use crate::sync::{Listener, Options};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::sync::Arc;

/// Newest first. A client asking for another version gets the newest.
const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Short: some clients repeat it after every tool's description.
const INSTRUCTIONS: &str = "Monomail: the user's mail, kept on this computer and synced with \
their servers, as the Monomail window shows it. Messages, mailboxes, drafts and the outbox have \
numeric ids from search_mail, list_mailboxes, list_drafts and list_outbox. Changes show here at \
once and reach the server soon after; act returns an undo_id. send waits out the user's Undo Send \
delay. A failed call ends with (error: code).";

/// Runs the server on the user's mail until stdin closes. Without a
/// profile, every tool is offered. Stdout is the protocol, so nothing
/// else may print there.
pub fn serve_stdio(profile: Option<Profile>) -> std::io::Result<()> {
    let dir = crate::support_dir().ok_or_else(|| std::io::Error::other("no home folder"))?;
    let quiet: Listener = Arc::new(|_| {});
    let mail = Mail::open(
        &dir,
        Options {
            watch: false,
            every: None,
        },
        quiet,
    )
    .map_err(std::io::Error::other)?;
    let mut server = Server::new(Arc::new(mail), profile.unwrap_or(Profile::All));
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.handle(&message),
            Err(e) => Some(error(&Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

pub struct Server {
    profile: Profile,
    session: Session,
}

impl Server {
    pub fn new(mail: Arc<Mail>, profile: Profile) -> Self {
        Self {
            profile,
            session: Session::new(mail),
        }
    }

    fn offers(&self, tool: &tools::Tool) -> bool {
        self.profile.offers(tool.profile)
    }

    /// Handles one message and returns the reply. Notifications and
    /// responses get none.
    pub fn handle(&mut self, message: &Value) -> Option<Value> {
        let method = message.get("method")?.as_str()?;
        let id = message.get("id")?;
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        Some(match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let version = PROTOCOL_VERSIONS
                    .iter()
                    .find(|v| Some(**v) == asked)
                    .unwrap_or(&PROTOCOL_VERSIONS[0]);
                result(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "monomail", "version": crate::VERSION},
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => result(id, json!({})),
            "tools/list" => result(
                id,
                json!({ "tools": tools::list(|tool| self.offers(tool)) }),
            ),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                match tools::TOOLS
                    .iter()
                    .find(|tool| tool.name == name && self.offers(tool))
                {
                    Some(tool) => {
                        // MCP lets a call without parameters leave out `arguments`.
                        let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                        result(id, tools::answer(tool.run(&mut self.session, arguments)))
                    }
                    None => error(id, -32602, &format!("unknown tool {name}")),
                }
            }
            _ => error(id, -32601, &format!("unknown method {method}")),
        })
    }
}

fn result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}
