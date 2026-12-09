//! Passwords and tokens, kept out of `accounts.json`: in the login keychain
//! on macOS, in the Secret Service through `secret-tool` on Linux, and in a
//! file only the user can read where neither is available, as in tests.

use crate::model::AccountId;
use std::path::PathBuf;

const SERVICE: &str = if crate::DEV {
    "Monomail (Dev)"
} else {
    "Monomail"
};

/// What's kept for an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Password,
    RefreshToken,
    /// A second password for sending, where the outgoing server has its
    /// own, as Proton Mail Bridge's can.
    SmtpPassword,
    /// Proton's second password, which unlocks the mail keys, for an
    /// account in two-password mode.
    MailboxPassword,
    /// The passphrase Proton's mail keys unlock with, derived from the
    /// mailbox password at sign-in, when the API still hands out the salts.
    KeyPassphrase,
    /// The id of a Proton API session; its refresh token is `RefreshToken`.
    SessionUid,
}

impl Kind {
    /// Every kind, for forgetting an account.
    pub const ALL: [Kind; 6] = [
        Kind::Password,
        Kind::RefreshToken,
        Kind::SmtpPassword,
        Kind::MailboxPassword,
        Kind::KeyPassphrase,
        Kind::SessionUid,
    ];

    fn key(self, account: &AccountId) -> String {
        match self {
            Kind::Password => format!("{account}:password"),
            Kind::RefreshToken => format!("{account}:refresh"),
            Kind::SmtpPassword => format!("{account}:smtp-password"),
            Kind::MailboxPassword => format!("{account}:mailbox-password"),
            Kind::KeyPassphrase => format!("{account}:key-passphrase"),
            Kind::SessionUid => format!("{account}:session-uid"),
        }
    }
}

#[derive(Clone)]
pub enum Secrets {
    System,
    /// A JSON file, for tests and for systems without a keyring.
    File(PathBuf),
}

impl Secrets {
    pub fn get(&self, account: &AccountId, kind: Kind) -> Option<String> {
        let key = kind.key(account);
        match self {
            Secrets::System => system::get(&key).or_else(|| file_get(&fallback()?, &key)),
            Secrets::File(path) => file_get(path, &key),
        }
    }

    pub fn set(&self, account: &AccountId, kind: Kind, value: &str) -> Result<(), String> {
        let key = kind.key(account);
        match self {
            Secrets::System => system::set(&key, value).or_else(|e| {
                log::warn(&format!(
                    "keyring unavailable ({e}); keeping the secret in a file"
                ));
                file_set(&fallback().ok_or("no support folder")?, &key, Some(value))
            }),
            Secrets::File(path) => file_set(path, &key, Some(value)),
        }
    }

    pub fn forget(&self, account: &AccountId) {
        for kind in Kind::ALL {
            self.remove(account, kind);
        }
    }

    pub fn remove(&self, account: &AccountId, kind: Kind) {
        let key = kind.key(account);
        match self {
            Secrets::System => {
                system::remove(&key);
                if let Some(path) = fallback() {
                    let _ = file_set(&path, &key, None);
                }
            }
            Secrets::File(path) => {
                let _ = file_set(path, &key, None);
            }
        }
    }
}

fn fallback() -> Option<PathBuf> {
    crate::support_dir().map(|dir| dir.join("secrets.json"))
}

fn file_get(path: &PathBuf, key: &str) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let map: std::collections::BTreeMap<String, String> = serde_json::from_slice(&bytes).ok()?;
    map.get(key).cloned()
}

fn file_set(path: &PathBuf, key: &str, value: Option<&str>) -> Result<(), String> {
    let mut map: std::collections::BTreeMap<String, String> = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    match value {
        Some(value) => map.insert(key.into(), value.into()),
        None => map.remove(key),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec(&map).map_err(|e| e.to_string())?;
    crate::write_atomically(path, &bytes).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

mod log {
    pub fn warn(message: &str) {
        eprintln!("monomail: {message}");
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::SERVICE;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    pub fn get(key: &str) -> Option<String> {
        get_generic_password(SERVICE, key)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    }

    pub fn set(key: &str, value: &str) -> Result<(), String> {
        set_generic_password(SERVICE, key, value.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn remove(key: &str) {
        let _ = delete_generic_password(SERVICE, key);
    }
}

#[cfg(not(target_os = "macos"))]
mod system {
    //! libsecret's `secret-tool`, which talks to GNOME Keyring or KWallet.
    use super::SERVICE;
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn get(key: &str) -> Option<String> {
        let out = Command::new("secret-tool")
            .args(["lookup", "service", SERVICE, "key", key])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        (out.status.success() && !out.stdout.is_empty())
            .then(|| String::from_utf8(out.stdout).ok())
            .flatten()
    }

    pub fn set(key: &str, value: &str) -> Result<(), String> {
        let mut child = Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &format!("{SERVICE} {key}"),
                "service",
                SERVICE,
                "key",
                key,
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        child
            .stdin
            .take()
            .ok_or("no stdin")?
            .write_all(value.as_bytes())
            .map_err(|e| e.to_string())?;
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    pub fn remove(key: &str) {
        let _ = Command::new("secret-tool")
            .args(["clear", "service", SERVICE, "key", key])
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_keeps_and_forgets_secrets_per_account() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Secrets::File(dir.path().join("s.json"));
        let (a, b) = (AccountId("a".into()), AccountId("b".into()));
        secrets.set(&a, Kind::Password, "pw").unwrap();
        secrets.set(&b, Kind::RefreshToken, "tok").unwrap();
        assert_eq!(secrets.get(&a, Kind::Password).as_deref(), Some("pw"));
        assert_eq!(secrets.get(&a, Kind::RefreshToken), None);
        secrets.forget(&a);
        assert_eq!(secrets.get(&a, Kind::Password), None);
        assert_eq!(secrets.get(&b, Kind::RefreshToken).as_deref(), Some("tok"));
    }
}
