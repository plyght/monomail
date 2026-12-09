//! Rules that sort new mail as it arrives, in `rules.json` in the support
//! folder, as Gmail's filters and Mail's rules do.

use crate::Result;
use crate::actions::Action;
use crate::model::{AccountId, MessageId, Role};
use crate::store::Store;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    From,
    /// To or Cc.
    To,
    Subject,
    Body,
    /// The mailing list it came through.
    List,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Test {
    Contains,
    Is,
    StartsWith,
    EndsWith,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Condition {
    pub field: Field,
    pub test: Test,
    pub value: String,
}

/// What a rule does, by name rather than id, so a rule survives a resync.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Then {
    MarkRead,
    Star,
    Archive,
    Trash,
    Junk,
    /// Into the mailbox or label with this name or path.
    MoveTo {
        mailbox: String,
    },
    Label {
        label: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Rule {
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Only for this account's mail; every account's if none.
    #[serde(default)]
    pub account: Option<AccountId>,
    /// Whether every condition must hold, or any one.
    #[serde(default = "yes")]
    pub all: bool,
    pub conditions: Vec<Condition>,
    pub then: Vec<Then>,
}

fn yes() -> bool {
    true
}

#[derive(Clone)]
pub struct Rules {
    path: PathBuf,
}

impl Rules {
    pub fn at(path: impl Into<PathBuf>) -> Rules {
        Rules { path: path.into() }
    }

    pub fn list(&self) -> Vec<Rule> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, rules: &[Rule]) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(rules).map_err(std::io::Error::other)?;
        crate::write_atomically(&self.path, &bytes)
    }
}

/// What a message offers rules to test.
pub struct Facts {
    pub account: AccountId,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub body: String,
    pub list: String,
}

impl Facts {
    pub fn of(store: &Store, message: MessageId) -> Result<Facts> {
        let summary = store.summary_of(message)?;
        let body = store
            .message(message)?
            .map(|m| {
                m.text
                    .or(m.html.as_deref().map(crate::html::to_text))
                    .unwrap_or_default()
            })
            .unwrap_or_else(|| summary.snippet.clone());
        let recipients = store.message(message)?.map(|m| m.cc).unwrap_or_default();
        Ok(Facts {
            account: summary.account,
            from: format!(
                "{} {}",
                summary.from.name.unwrap_or_default(),
                summary.from.email
            ),
            to: summary
                .to
                .iter()
                .chain(&recipients)
                .map(|a| a.email.clone())
                .collect::<Vec<_>>()
                .join(" "),
            subject: summary.subject,
            body,
            list: store.list_id(message)?.unwrap_or_default(),
        })
    }
}

impl Condition {
    pub fn holds(&self, facts: &Facts) -> bool {
        let haystack = match self.field {
            Field::From => &facts.from,
            Field::To => &facts.to,
            Field::Subject => &facts.subject,
            Field::Body => &facts.body,
            Field::List => &facts.list,
        }
        .to_lowercase();
        let needle = self.value.trim().to_lowercase();
        if needle.is_empty() {
            return false;
        }
        match self.test {
            Test::Contains => haystack.contains(&needle),
            // From and To hold a name and addresses: Is matches one word.
            Test::Is => haystack == needle || haystack.split_whitespace().any(|w| w == needle),
            Test::StartsWith => haystack.trim_start().starts_with(&needle),
            Test::EndsWith => haystack.trim_end().ends_with(&needle),
        }
    }
}

impl Rule {
    pub fn matches(&self, facts: &Facts) -> bool {
        if !self.enabled || self.conditions.is_empty() {
            return false;
        }
        if self.account.as_ref().is_some_and(|a| a != &facts.account) {
            return false;
        }
        if self.all {
            self.conditions.iter().all(|c| c.holds(facts))
        } else {
            self.conditions.iter().any(|c| c.holds(facts))
        }
    }
}

/// The actions the matching rules call for on `message`.
pub fn actions(store: &Store, rules: &[Rule], message: MessageId) -> Result<Vec<Action>> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let facts = Facts::of(store, message)?;
    let mailboxes = store.mailboxes(Some(&facts.account))?;
    let named = |name: &str| {
        mailboxes
            .iter()
            .find(|m| m.path.eq_ignore_ascii_case(name) || m.name.eq_ignore_ascii_case(name))
            .map(|m| m.id)
    };
    let mut out = Vec::new();
    for rule in rules.iter().filter(|r| r.matches(&facts)) {
        for then in &rule.then {
            out.push(match then {
                Then::MarkRead => Action::Read { read: true },
                Then::Star => Action::Star { starred: true },
                Then::Archive => Action::Archive,
                Then::Trash => Action::Trash,
                Then::Junk => Action::Junk { junk: true },
                Then::MoveTo { mailbox } => match named(mailbox) {
                    Some(to) => Action::Move { from: None, to },
                    None => continue,
                },
                Then::Label { label } => match named(label) {
                    Some(mailbox)
                        if mailboxes
                            .iter()
                            .any(|m| m.id == mailbox && m.role == Role::Custom) =>
                    {
                        Action::Label { mailbox, add: true }
                    }
                    _ => continue,
                },
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            account: AccountId("a".into()),
            from: "Shop Receipts receipts@shop.com".into(),
            to: "me@x.org".into(),
            subject: "Your order #12".into(),
            body: "Thanks".into(),
            list: String::new(),
        }
    }

    #[test]
    fn rules_match_all_or_any_and_only_their_account() {
        let c = |field, test, value: &str| Condition {
            field,
            test,
            value: value.into(),
        };
        let mut rule = Rule {
            name: "Receipts".into(),
            enabled: true,
            account: None,
            all: true,
            conditions: vec![
                c(Field::From, Test::Is, "receipts@shop.com"),
                c(Field::Subject, Test::StartsWith, "your order"),
            ],
            then: vec![Then::Archive],
        };
        assert!(rule.matches(&facts()));
        rule.conditions
            .push(c(Field::Body, Test::Contains, "refund"));
        assert!(!rule.matches(&facts()));
        rule.all = false;
        assert!(rule.matches(&facts()));
        rule.account = Some(AccountId("b".into()));
        assert!(!rule.matches(&facts()));
    }
}
