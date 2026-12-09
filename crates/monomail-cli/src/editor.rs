//! Writing in the user's editor: a message as headers, a blank line and
//! the body, as mail has always looked.

use crate::error::{CliError, Result};
use monomail_core::compose::{self, Draft};
use monomail_core::config::Config;
use monomail_core::model::Address;
use std::io::Write;
use std::path::PathBuf;

/// The editor: config.lua's, `$VISUAL`, `$EDITOR`, then `vi`.
pub fn command(config: &Config) -> String {
    config
        .cli
        .editor
        .clone()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| {
            std::env::var("VISUAL")
                .ok()
                .filter(|e| !e.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|e| !e.trim().is_empty())
        })
        .unwrap_or_else(|| "vi".into())
}

/// Opens `text` in the editor in a private temporary file and returns
/// what was saved.
pub fn edit(config: &Config, text: &str, suffix: &str) -> Result<String> {
    let path = temp_path(suffix);
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(text.as_bytes())?;
    }
    let editor = command(config);
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&path)
        .status();
    let result = match status {
        Ok(status) if status.success() => std::fs::read_to_string(&path).map_err(CliError::from),
        Ok(status) => Err(CliError::failed(format!(
            "The editor ({editor}) quit with {status}; nothing was kept."
        ))),
        Err(e) => Err(
            CliError::failed(format!("Couldn't start the editor ({editor}): {e}."))
                .hint("Set cli.editor in config.lua, or $EDITOR."),
        ),
    };
    let _ = std::fs::remove_file(&path);
    result
}

fn temp_path(suffix: &str) -> PathBuf {
    let nonce: u64 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    std::env::temp_dir().join(format!("mm-{}-{nonce}{suffix}", std::process::id()))
}

const GUIDE: &str = "# Write the message below the blank line. Lines starting with # up\n\
# here are ignored. Repeat Attach: for more files. Save an empty body\n\
# with no To: to give up.\n";

/// A draft as text for the editor.
pub fn draft_to_text(draft: &Draft) -> String {
    let list = |people: &[Address]| {
        people
            .iter()
            .map(Address::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = String::new();
    out.push_str(GUIDE);
    out.push_str(&format!("From: {}\n", draft.from));
    out.push_str(&format!("To: {}\n", list(&draft.to)));
    out.push_str(&format!("Cc: {}\n", list(&draft.cc)));
    out.push_str(&format!("Bcc: {}\n", list(&draft.bcc)));
    out.push_str(&format!("Subject: {}\n", draft.subject));
    for attachment in &draft.attachments {
        match &attachment.source {
            compose::Source::File { path } => {
                out.push_str(&format!("Attach: {}\n", path.display()));
            }
            // A forwarded attachment stays; it isn't a file to name.
            compose::Source::Message { .. } => {
                out.push_str(&format!("# Forwarding: {}\n", attachment.name));
            }
        }
    }
    out.push('\n');
    out.push_str(&draft.body);
    if !draft.body.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Reads the editor's text back over `draft`. Attachments named by path
/// replace the file attachments; forwarded ones stay.
pub fn text_to_draft(text: &str, mut draft: Draft) -> Result<Draft> {
    let (head, body) = match text.find("\n\n") {
        Some(at) => (&text[..at], &text[at + 2..]),
        None => (text, ""),
    };
    let mut attach = Vec::new();
    let mut from = None;
    for line in head.lines() {
        let line = line.trim_end();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(CliError::usage(format!(
                "\"{line}\" isn't a header; write the body after a blank line."
            )));
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "from" => from = Some(value.to_string()),
            "to" => draft.to = Address::parse_list(value),
            "cc" => draft.cc = Address::parse_list(value),
            "bcc" => draft.bcc = Address::parse_list(value),
            "subject" => draft.subject = value.to_string(),
            "attach" | "attachment" => {
                if !value.is_empty() {
                    attach.push(expand(value));
                }
            }
            other => {
                return Err(CliError::usage(format!(
                    "The header \"{other}\" isn't one mm knows: From, To, Cc, Bcc, Subject, Attach."
                )));
            }
        }
    }
    if let Some(from) = from
        && let Some(address) = Address::parse(&from)
    {
        draft.from = address;
    }
    draft
        .attachments
        .retain(|a| matches!(a.source, compose::Source::Message { .. }));
    for path in attach {
        draft.attachments.push(compose::attach_file(path)?);
    }
    draft.body = body.trim_end().to_string();
    Ok(draft)
}

/// `~/x` as a path in the home folder.
pub fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(rest))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monomail_core::model::AccountId;

    #[test]
    fn a_draft_survives_the_editor() {
        let draft = Draft {
            account: AccountId("me".into()),
            from: Address::new(Some("Me"), "me@example.com"),
            to: vec![Address::new(Some("Ann"), "ann@example.com")],
            subject: "Plan".into(),
            body: "Hello\n\nThanks".into(),
            ..Draft::default()
        };
        let text = draft_to_text(&draft);
        let back = text_to_draft(&text, draft.clone()).unwrap();
        assert_eq!(back, draft);
    }

    #[test]
    fn edits_are_read_back() {
        let draft = Draft::default();
        let text = "# guide\nTo: a@x.org, B <b@y.org>\nSubject:  Hi there \nCc:\n\nBody line\n\n> quoted\n\n";
        let back = text_to_draft(text, draft).unwrap();
        assert_eq!(back.to.len(), 2);
        assert_eq!(back.subject, "Hi there");
        assert!(back.cc.is_empty());
        assert_eq!(back.body, "Body line\n\n> quoted");
        assert!(text_to_draft("Nonsense line\n\nbody", Draft::default()).is_err());
        assert!(text_to_draft("X-Thing: 1\n\nbody", Draft::default()).is_err());
    }
}
