//! Organizing: create_mailbox, rename_mailbox, delete_mailbox, list_rules
//! and save_rules.

use super::Call;
use crate::mcp::contract::{Reply, ToolError};
use crate::mcp::session::Session;
use crate::model::{AccountId, MailboxId};
use crate::rules::Rule;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMailbox {
    account: AccountId,
    /// A / nests it in another.
    name: String,
}

#[derive(Serialize, JsonSchema)]
pub struct Asked {
    /// The change is queued for the server; list_mailboxes shows it after.
    pub queued: bool,
}

impl Call for CreateMailbox {
    type Out = Asked;

    fn run(self, session: &mut Session) -> Result<Reply<Asked>, ToolError> {
        session.mail.create_mailbox(&self.account, &self.name)?;
        Ok(Reply::new(
            format!(
                "Asked {}'s server to create {}.\n",
                self.account,
                self.name.trim()
            ),
            Asked { queued: true },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameMailbox {
    mailbox: MailboxId,
    name: String,
}

impl Call for RenameMailbox {
    type Out = Asked;

    fn run(self, session: &mut Session) -> Result<Reply<Asked>, ToolError> {
        if self.name.trim().is_empty() {
            return Err(ToolError::invalid("A mailbox needs a name."));
        }
        session.mail.rename_mailbox(self.mailbox, &self.name)?;
        Ok(Reply::new(
            format!(
                "Asked the server to rename mailbox {} to {}.\n",
                self.mailbox,
                self.name.trim()
            ),
            Asked { queued: true },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteMailbox {
    mailbox: MailboxId,
}

impl Call for DeleteMailbox {
    type Out = Asked;

    fn run(self, session: &mut Session) -> Result<Reply<Asked>, ToolError> {
        session.mail.delete_mailbox(self.mailbox)?;
        Ok(Reply::new(
            format!("Asked the server to delete mailbox {}.\n", self.mailbox),
            Asked { queued: true },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListRules {}

#[derive(Serialize, JsonSchema)]
pub struct RuleList {
    /// In the order they run.
    pub rules: Vec<Rule>,
}

fn lines(rules: &[Rule]) -> String {
    if rules.is_empty() {
        return "No rules.\n".into();
    }
    rules
        .iter()
        .map(|rule| {
            format!(
                "{}{}: {} condition(s), {} step(s)\n",
                rule.name,
                if rule.enabled { "" } else { " (off)" },
                rule.conditions.len(),
                rule.then.len()
            )
        })
        .collect()
}

impl Call for ListRules {
    type Out = RuleList;

    fn run(self, session: &mut Session) -> Result<Reply<RuleList>, ToolError> {
        let rules = session.mail.rules();
        Ok(Reply::new(lines(&rules), RuleList { rules }))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveRules {
    /// Every rule, in the order they run; replaces the saved ones.
    rules: Vec<Rule>,
}

impl Call for SaveRules {
    type Out = RuleList;

    fn run(self, session: &mut Session) -> Result<Reply<RuleList>, ToolError> {
        if let Some(rule) = self.rules.iter().find(|r| r.name.trim().is_empty()) {
            return Err(ToolError::invalid(format!(
                "Every rule needs a name; one with {} condition(s) has none.",
                rule.conditions.len()
            )));
        }
        session.mail.save_rules(&self.rules)?;
        let rules = session.mail.rules();
        Ok(Reply::new(
            format!("Saved.\n{}", lines(&rules)),
            RuleList { rules },
        ))
    }
}
