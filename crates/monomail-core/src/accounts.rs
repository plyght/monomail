//! The accounts the user added, in `accounts.json` in the support folder.
//! Passwords and tokens never go there: they live in [`crate::secrets`].

use crate::model::{AccountId, Address};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How a server's connection is protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// TLS from the first byte: IMAPS on 993, SMTPS on 465.
    Tls,
    /// Plain, upgraded with STARTTLS: IMAP on 143, submission on 587.
    StartTls,
    /// No encryption at all: only for a bridge on this computer, such as
    /// Proton Mail Bridge.
    Plain,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

impl Server {
    pub fn new(host: &str, port: u16, security: Security) -> Server {
        Server {
            host: host.into(),
            port,
            security,
        }
    }

    /// Whether it's this computer, where a bridge's own certificate is fine.
    pub fn is_local(&self) -> bool {
        matches!(self.host.as_str(), "127.0.0.1" | "localhost" | "::1")
    }
}

/// How an account signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    /// A password or app password, from the keychain.
    Password,
    /// An OAuth 2 refresh token, from the keychain.
    OAuth(OAuthProvider),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthProvider {
    Google,
    Microsoft,
}

/// What an account speaks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Protocol {
    Imap {
        imap: Server,
        smtp: Server,
        /// The user name to sign in with, when it isn't the address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<String>,
    },
    /// JMAP (RFC 8620/8621), as Fastmail and Stalwart serve it.
    Jmap {
        /// The session resource, such as `https://api.fastmail.com/jmap/session`.
        session_url: String,
    },
    /// Gmail's own API, which keeps labels and threads as Gmail does.
    Gmail,
    /// Proton Mail's own API, without Proton Mail Bridge. Experimental:
    /// Bridge stays the recommended way to use Proton.
    ProtonApi {
        /// The API's root, when it isn't Proton's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    /// What the sidebar calls it.
    pub label: String,
    pub name: String,
    pub email: String,
    /// Other addresses the user sends as, including aliases.
    #[serde(default)]
    pub aliases: Vec<Address>,
    pub protocol: Protocol,
    pub auth: Auth,
    /// The sidebar's dot, as `#rrggbb`.
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    /// How many days of mail to keep on this computer; none keeps it all.
    #[serde(default)]
    pub keep_days: Option<u32>,
}

impl Account {
    pub fn address(&self) -> Address {
        Address::new(Some(&self.name), &self.email)
    }

    /// Every address mail from this account may come from.
    pub fn identities(&self) -> Vec<Address> {
        std::iter::once(self.address())
            .chain(self.aliases.iter().cloned())
            .collect()
    }

    pub fn owns(&self, email: &str) -> bool {
        self.identities()
            .iter()
            .any(|a| a.email.eq_ignore_ascii_case(email))
    }
}

/// A provider people pick by name when adding an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Icloud,
    Gmail,
    Outlook,
    Yahoo,
    Fastmail,
    Proton,
    /// Proton's API directly, without Bridge. Experimental.
    ProtonApi,
    Other,
}

impl Preset {
    pub const ALL: [Preset; 8] = [
        Preset::Icloud,
        Preset::Gmail,
        Preset::Outlook,
        Preset::Yahoo,
        Preset::Fastmail,
        Preset::Proton,
        Preset::ProtonApi,
        Preset::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Preset::Icloud => "iCloud Mail",
            Preset::Gmail => "Gmail",
            Preset::Outlook => "Outlook",
            Preset::Yahoo => "Yahoo Mail",
            Preset::Fastmail => "Fastmail",
            Preset::Proton => "Proton Mail",
            Preset::ProtonApi => "Proton Mail — built in (experimental)",
            Preset::Other => "Other",
        }
    }

    /// What an account added with it is called at first.
    pub fn label(self) -> &'static str {
        match self {
            Preset::Proton | Preset::ProtonApi => "Proton",
            Preset::Other => "Mail",
            preset => preset.name().trim_end_matches(" Mail"),
        }
    }

    /// What signing in takes, in a line.
    pub fn hint(self) -> &'static str {
        match self {
            Preset::Icloud => "Use an app-specific password from account.apple.com.",
            Preset::Gmail => "Sign in with Google, or use an app password over IMAP.",
            Preset::Outlook => "Sign in with Microsoft.",
            Preset::Yahoo => "Use an app password from Yahoo's account security page.",
            Preset::Fastmail => "Use an app password with mail access; Fastmail speaks JMAP.",
            Preset::Proton => "Run Proton Mail Bridge and use the password it shows.",
            Preset::ProtonApi => {
                "Experimental: talks to Proton directly, without Bridge. Bridge is still \
                 the recommended way. Use your Proton password."
            }
            Preset::Other => "Your provider's IMAP and SMTP servers.",
        }
    }

    /// Guesses the provider from an address's domain.
    pub fn for_email(email: &str) -> Preset {
        let domain = email.rsplit('@').next().unwrap_or("").to_ascii_lowercase();
        match domain.as_str() {
            "icloud.com" | "me.com" | "mac.com" => Preset::Icloud,
            "gmail.com" | "googlemail.com" => Preset::Gmail,
            "outlook.com" | "hotmail.com" | "live.com" | "msn.com" => Preset::Outlook,
            "yahoo.com" | "ymail.com" | "rocketmail.com" => Preset::Yahoo,
            "fastmail.com" | "fastmail.fm" | "messagingengine.com" => Preset::Fastmail,
            "proton.me" | "protonmail.com" | "pm.me" | "protonmail.ch" => Preset::Proton,
            _ => Preset::Other,
        }
    }

    /// The protocol and sign-in this provider takes for `email`, or none for
    /// Other, which needs the servers typed in.
    pub fn settings(self, email: &str) -> Option<(Protocol, Auth)> {
        let imap = |imap: Server, smtp: Server| Protocol::Imap {
            imap,
            smtp,
            login: None,
        };
        Some(match self {
            Preset::Icloud => (
                Protocol::Imap {
                    imap: Server::new("imap.mail.me.com", 993, Security::Tls),
                    smtp: Server::new("smtp.mail.me.com", 587, Security::StartTls),
                    // iCloud signs in with the name before the @.
                    login: email.split('@').next().map(String::from),
                },
                Auth::Password,
            ),
            Preset::Gmail => (Protocol::Gmail, Auth::OAuth(OAuthProvider::Google)),
            Preset::Outlook => (
                imap(
                    Server::new("outlook.office365.com", 993, Security::Tls),
                    Server::new("smtp.office365.com", 587, Security::StartTls),
                ),
                Auth::OAuth(OAuthProvider::Microsoft),
            ),
            Preset::Yahoo => (
                imap(
                    Server::new("imap.mail.yahoo.com", 993, Security::Tls),
                    Server::new("smtp.mail.yahoo.com", 465, Security::Tls),
                ),
                Auth::Password,
            ),
            Preset::Fastmail => (
                Protocol::Jmap {
                    session_url: "https://api.fastmail.com/jmap/session".into(),
                },
                Auth::Password,
            ),
            Preset::Proton => (
                imap(
                    Server::new("127.0.0.1", 1143, Security::StartTls),
                    Server::new("127.0.0.1", 1025, Security::StartTls),
                ),
                Auth::Password,
            ),
            Preset::ProtonApi => (Protocol::ProtonApi { api: None }, Auth::Password),
            Preset::Other => return None,
        })
    }
}

/// Gmail over IMAP, for someone with an app password and no OAuth client.
pub fn gmail_imap() -> Protocol {
    Protocol::Imap {
        imap: Server::new("imap.gmail.com", 993, Security::Tls),
        smtp: Server::new("smtp.gmail.com", 465, Security::Tls),
        login: None,
    }
}

/// The accounts file.
#[derive(Clone)]
pub struct Accounts {
    path: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    accounts: Vec<Account>,
}

impl Accounts {
    pub fn at(path: impl Into<PathBuf>) -> Accounts {
        Accounts { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn list(&self) -> Vec<Account> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .map(|file| file.accounts)
            .unwrap_or_default()
    }

    pub fn get(&self, id: &AccountId) -> Option<Account> {
        self.list().into_iter().find(|a| &a.id == id)
    }

    /// Adds `account`, or replaces the one with its id.
    pub fn save(&self, account: Account) -> std::io::Result<()> {
        let mut accounts = self.list();
        match accounts.iter_mut().find(|a| a.id == account.id) {
            Some(slot) => *slot = account,
            None => accounts.push(account),
        }
        self.write(accounts)
    }

    pub fn remove(&self, id: &AccountId) -> std::io::Result<()> {
        let mut accounts = self.list();
        accounts.retain(|a| &a.id != id);
        self.write(accounts)
    }

    /// Puts the accounts in this order, for the sidebar.
    pub fn reorder(&self, order: &[AccountId]) -> std::io::Result<()> {
        let mut accounts = self.list();
        accounts.sort_by_key(|a| {
            order
                .iter()
                .position(|id| id == &a.id)
                .unwrap_or(usize::MAX)
        });
        self.write(accounts)
    }

    fn write(&self, accounts: Vec<Account>) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(&File { accounts }).map_err(std::io::Error::other)?;
        crate::write_atomically(&self.path, &bytes)
    }

    /// An id no account has, from the address.
    pub fn new_id(&self, email: &str) -> AccountId {
        let base: String = email
            .split('@')
            .next()
            .unwrap_or("account")
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        let base = if base.is_empty() {
            "account".into()
        } else {
            base
        };
        let taken = self.list();
        let mut id = base.clone();
        let mut n = 2;
        while taken.iter().any(|a| a.id.0 == id) {
            id = format!("{base}{n}");
            n += 1;
        }
        AccountId(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_are_guessed_from_the_domain() {
        assert_eq!(Preset::for_email("a@icloud.com"), Preset::Icloud);
        assert_eq!(Preset::for_email("a@PM.me"), Preset::Proton);
        assert_eq!(Preset::for_email("a@example.com"), Preset::Other);
        let Some((Protocol::Imap { login, .. }, _)) = Preset::Icloud.settings("jo@icloud.com")
        else {
            panic!("iCloud speaks IMAP");
        };
        assert_eq!(login.as_deref(), Some("jo"));
        // Bridge stays the default for Proton's domains.
        assert_eq!(Preset::for_email("a@proton.me"), Preset::Proton);
    }

    #[test]
    fn the_proton_api_protocol_reads_and_writes_plainly() {
        let protocol = Preset::ProtonApi.settings("a@proton.me").unwrap().0;
        let json = serde_json::to_string(&protocol).unwrap();
        assert_eq!(json, r#"{"kind":"proton_api"}"#);
        assert_eq!(serde_json::from_str::<Protocol>(&json).unwrap(), protocol);
        // Accounts saved before it still read.
        let old = r#"{"kind":"jmap","session_url":"https://x"}"#;
        assert!(serde_json::from_str::<Protocol>(old).is_ok());
    }

    #[test]
    fn accounts_save_replace_and_get_fresh_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = Accounts::at(dir.path().join("accounts.json"));
        let (protocol, auth) = Preset::Fastmail.settings("me@fastmail.com").unwrap();
        let mut account = Account {
            id: store.new_id("me@fastmail.com"),
            label: "Fastmail".into(),
            name: "Me".into(),
            email: "me@fastmail.com".into(),
            aliases: vec![],
            protocol,
            auth,
            color: None,
            signature: None,
            keep_days: None,
        };
        store.save(account.clone()).unwrap();
        assert_eq!(store.new_id("me@other.com").0, "me2");
        account.label = "Work".into();
        store.save(account.clone()).unwrap();
        assert_eq!(store.list(), vec![account]);
    }
}
