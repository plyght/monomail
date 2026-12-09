//! Proton's HTTP API: requests, errors, sessions and signing in.
//!
//! Monomail says who it is in `x-pm-appversion` and never poses as one of
//! Proton's own apps. When Proton asks for a human check (code 9001), the
//! user does it in a browser; nothing here gets around it.

use crate::{Error, ErrorCode, Result};
use proton_crypto_account::proton_crypto::srp::SRPProvider;
use proton_crypto_account::proton_crypto::{self, ProtonSRP};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Proton's API root.
pub const API: &str = "https://mail.proton.me/api";
/// Where a person answers Proton's human check.
const VERIFY: &str = "https://verify.proton.me/";
/// The most a response body may be: a 25 MB attachment, with room.
const BODY_LIMIT: u64 = 128 * 1024 * 1024;

/// Monomail's own name and version, as Proton's API asks every client to
/// give: `<platform>-<app>@<version>`.
pub fn app_version() -> String {
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    format!("{platform}-monomail@{}", crate::VERSION)
}

/// A signed-in session.
#[derive(Clone, PartialEq, Eq)]
pub struct Tokens {
    pub uid: String,
    pub access: String,
    pub refresh: String,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tokens([hidden])")
    }
}

/// The answer to a human check, done in a browser, sent with the next try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verification {
    pub token: String,
    /// The check's kinds, comma-separated, as Proton named them.
    pub methods: String,
}

impl Verification {
    /// Reads the token and methods back out of a check's link.
    pub fn from_url(link: &str) -> Option<Verification> {
        let parsed = url::Url::parse(link.trim()).ok()?;
        let mut token = None;
        let mut methods = None;
        for (key, value) in parsed.query_pairs() {
            match key.as_ref() {
                "token" => token = Some(value.into_owned()),
                "methods" => methods = Some(value.into_owned()),
                _ => {}
            }
        }
        Some(Verification {
            token: token.filter(|t| !t.is_empty())?,
            methods: methods.unwrap_or_else(|| "captcha".into()),
        })
    }

    fn url(&self) -> String {
        let mut link = url::Url::parse(VERIFY).expect("a valid URL");
        link.query_pairs_mut()
            .append_pair("methods", &self.methods)
            .append_pair("token", &self.token);
        link.into()
    }
}

/// The human check's link in an error from signing in, if Proton asked
/// for one.
pub fn verification_url(error: &Error) -> Option<String> {
    let start = error.message.find(VERIFY)?;
    let rest = &error.message[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches(['.', ',']).to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

type Shared = Arc<Mutex<Option<Tokens>>>;
type Persist = Arc<dyn Fn(&Tokens) + Send + Sync>;

/// Sessions by account, shared by every connection in this process, so the
/// sync worker and the watcher never refresh the same token twice: Proton
/// hands out a new refresh token each time and the old one stops working.
fn sessions() -> &'static Mutex<HashMap<String, Shared>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Shared>>> = OnceLock::new();
    SESSIONS.get_or_init(Mutex::default)
}

/// A client for one account's API.
pub struct Api {
    base: String,
    agent: ureq::Agent,
    session: Shared,
    /// Saves a refreshed session, so the next start can resume it.
    persist: Option<Persist>,
    verification: Option<Verification>,
}

impl Api {
    /// A client sharing `key`'s session with every other client for it.
    pub fn new(base: Option<&str>, key: &str) -> Api {
        let session = sessions()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_string())
            .or_default()
            .clone();
        Api {
            base: base.unwrap_or(API).trim_end_matches('/').to_string(),
            agent: super::super::http(),
            session,
            persist: None,
            verification: None,
        }
    }

    pub fn on_refresh(&mut self, persist: impl Fn(&Tokens) + Send + Sync + 'static) {
        self.persist = Some(Arc::new(persist));
    }

    pub fn tokens(&self) -> Option<Tokens> {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_tokens(&self, tokens: Option<Tokens>) {
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) = tokens;
    }

    pub fn with_verification(&mut self, verification: Option<Verification>) {
        self.verification = verification;
    }

    // Requests

    fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&(String, Vec<u8>)>,
        tokens: Option<&Tokens>,
        as_get: bool,
    ) -> Result<(u16, Vec<u8>)> {
        let url = format!("{}{path}", self.base);
        macro_rules! dress {
            ($request:expr) => {{
                let mut request = $request
                    .header("x-pm-appversion", app_version())
                    .header("Accept", "application/vnd.protonmail.v1+json");
                if let Some(tokens) = tokens {
                    request = request
                        .header("x-pm-uid", &tokens.uid)
                        .header("Authorization", format!("Bearer {}", tokens.access));
                }
                if let Some(check) = &self.verification {
                    request = request
                        .header("x-pm-human-verification-token", &check.token)
                        .header("x-pm-human-verification-token-type", &check.methods);
                }
                if as_get {
                    request = request.header("X-HTTP-Method-Override", "GET");
                }
                request
            }};
        }
        let result = match method {
            Method::Get => dress!(self.agent.get(&url)).call(),
            Method::Delete => dress!(self.agent.delete(&url)).call(),
            Method::Post | Method::Put => {
                let request = match method {
                    Method::Put => dress!(self.agent.put(&url)),
                    _ => dress!(self.agent.post(&url)),
                };
                match body {
                    Some((content_type, bytes)) => {
                        request.content_type(content_type).send(&bytes[..])
                    }
                    None => request.send_empty(),
                }
            }
        };
        let mut response = result.map_err(super::super::network)?;
        let status = response.status().as_u16();
        let bytes = response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_vec()
            .map_err(super::super::network)?;
        Ok((status, bytes))
    }

    /// Calls `path`, refreshing the session once if it expired.
    pub fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<(String, Vec<u8>)>,
    ) -> Result<Vec<u8>> {
        self.call_with(method, path, body, false)
    }

    fn call_with(
        &self,
        method: Method,
        path: &str,
        body: Option<(String, Vec<u8>)>,
        as_get: bool,
    ) -> Result<Vec<u8>> {
        let tokens = self.tokens();
        let (status, bytes) = self.send(method, path, body.as_ref(), tokens.as_ref(), as_get)?;
        if status == 401 && tokens.is_some() {
            let fresh = self.refresh_after(tokens.as_ref())?;
            let (status, bytes) = self.send(method, path, body.as_ref(), Some(&fresh), as_get)?;
            check(status, &bytes)?;
            return Ok(bytes);
        }
        check(status, &bytes)?;
        Ok(bytes)
    }

    /// Calls `path` with a JSON body, or none, and reads the JSON reply.
    pub fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let body = body.map(|v| {
            (
                "application/json".to_string(),
                serde_json::to_vec(&v).unwrap_or_default(),
            )
        });
        let bytes = self.call(method, path, body)?;
        parse(&bytes)
    }

    /// A GET with a JSON body, which Proton takes as a POST that says so,
    /// for listings with long filters.
    pub fn json_as_get<T: DeserializeOwned>(&self, path: &str, body: Value) -> Result<T> {
        let body = (
            "application/json".to_string(),
            serde_json::to_vec(&body).unwrap_or_default(),
        );
        let bytes = self.call_with(Method::Post, path, Some(body), true)?;
        parse(&bytes)
    }

    // Sessions

    /// A fresh session, unless another connection already got one since
    /// `stale` was read.
    fn refresh_after(&self, stale: Option<&Tokens>) -> Result<Tokens> {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        let current = session.clone().ok_or_else(signed_out)?;
        if Some(&current) != stale {
            return Ok(current);
        }
        let fresh = self.refresh(&current)?;
        *session = Some(fresh.clone());
        drop(session);
        if let Some(persist) = &self.persist {
            persist(&fresh);
        }
        Ok(fresh)
    }

    /// Trades a session's refresh token for new tokens.
    pub fn refresh(&self, tokens: &Tokens) -> Result<Tokens> {
        let state: [u8; 16] = proton_crypto::generate_secure_random_bytes();
        let body = json!({
            "UID": tokens.uid,
            "RefreshToken": tokens.refresh,
            "ResponseType": "token",
            "GrantType": "refresh_token",
            "RedirectURI": "https://protonmail.ch",
            "State": hex(&state),
        });
        let uid_only = Tokens {
            uid: tokens.uid.clone(),
            access: String::new(),
            refresh: String::new(),
        };
        let bytes = serde_json::to_vec(&body).unwrap_or_default();
        let (status, reply) = self.send_uid(
            "/auth/v4/refresh",
            ("application/json".to_string(), bytes),
            &uid_only,
        )?;
        check(status, &reply).map_err(|e| match e.code {
            ErrorCode::Network => e,
            ErrorCode::Server if status >= 500 => e,
            _ => signed_out(),
        })?;
        let auth: AuthReply = parse(&reply)?;
        Ok(Tokens {
            uid: auth.uid.unwrap_or_else(|| tokens.uid.clone()),
            access: auth.access_token,
            refresh: auth.refresh_token,
        })
    }

    /// A POST that names the session but carries no access token.
    fn send_uid(
        &self,
        path: &str,
        body: (String, Vec<u8>),
        tokens: &Tokens,
    ) -> Result<(u16, Vec<u8>)> {
        let url = format!("{}{path}", self.base);
        let result = self
            .agent
            .post(&url)
            .header("x-pm-appversion", app_version())
            .header("Accept", "application/vnd.protonmail.v1+json")
            .header("x-pm-uid", &tokens.uid)
            .content_type(&body.0)
            .send(&body.1[..]);
        let mut response = result.map_err(super::super::network)?;
        let status = response.status().as_u16();
        let bytes = response
            .body_mut()
            .read_to_vec()
            .map_err(super::super::network)?;
        Ok((status, bytes))
    }

    /// Ends the session on the server, when it's no longer wanted.
    pub fn sign_out(&self) {
        if self.tokens().is_some() {
            let _ = self.call(Method::Delete, "/auth/v4", None);
        }
        self.set_tokens(None);
    }

    /// Signs in with SRP, and the second factor if the account has one.
    /// Leaves the session in this client; it isn't persisted here.
    pub fn sign_in(&self, email: &str, password: &str, totp: Option<&str>) -> Result<SignedIn> {
        self.set_tokens(None);
        let info: AuthInfo = self.json(
            Method::Post,
            "/auth/v4/info",
            Some(json!({ "Username": email })),
        )?;
        let srp = ProtonSRP::new_sync();
        let version = u8::try_from(info.version).unwrap_or(4);
        let proof = srp
            .generate_client_proof(
                email,
                password,
                version,
                &info.salt,
                &info.modulus,
                &info.server_ephemeral,
            )
            .map_err(|e| {
                Error::new(
                    ErrorCode::Server,
                    format!("Proton's sign-in challenge didn't check out: {e}"),
                )
            })?;
        let auth: AuthReply = self.json(
            Method::Post,
            "/auth/v4",
            Some(json!({
                "Username": email,
                "ClientEphemeral": proof.ephemeral,
                "ClientProof": proof.proof,
                "SRPSession": info.srp_session,
            })),
        )?;
        if !proof.compare_server_proof(auth.server_proof.as_deref().unwrap_or("")) {
            return Err(Error::new(
                ErrorCode::Auth,
                "Proton's answer to the sign-in didn't prove it knows the password, so \
                 Monomail stopped.",
            ));
        }
        self.set_tokens(Some(Tokens {
            uid: auth.uid.clone().unwrap_or_default(),
            access: auth.access_token.clone(),
            refresh: auth.refresh_token.clone(),
        }));
        let two_factor = auth.two_factor.enabled;
        if two_factor != 0 {
            if two_factor & TOTP == 0 {
                self.sign_out();
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "This Proton account signs in with a security key, which Monomail's \
                     built-in Proton support can't use yet. Use Proton Mail Bridge instead.",
                ));
            }
            let Some(code) = totp.map(str::trim).filter(|c| !c.is_empty()) else {
                self.sign_out();
                return Err(Error::new(ErrorCode::Auth, NEEDS_CODE));
            };
            self.json::<Value>(
                Method::Post,
                "/auth/v4/2fa",
                Some(json!({ "TwoFactorCode": code })),
            )
            .inspect_err(|_| self.sign_out())?;
        }
        Ok(SignedIn {
            two_passwords: auth.password_mode == 2,
        })
    }
}

/// What signing in learned beyond the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedIn {
    /// Whether the account keeps a second password for its mail.
    pub two_passwords: bool,
}

pub(super) const NEEDS_CODE: &str = "This Proton account has two-factor authentication. Type \
                                     the code from your authenticator app, then try again.";

/// The two-factor bit for an authenticator app's codes; 2 is a security key.
const TOTP: u32 = 1;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthInfo {
    version: u32,
    modulus: String,
    server_ephemeral: String,
    salt: String,
    #[serde(rename = "SRPSession")]
    srp_session: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthReply {
    #[serde(rename = "UID", default)]
    uid: Option<String>,
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    server_proof: Option<String>,
    #[serde(rename = "2FA", default)]
    two_factor: TwoFactor,
    #[serde(default)]
    password_mode: u32,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TwoFactor {
    #[serde(default)]
    enabled: u32,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn signed_out() -> Error {
    Error::new(
        ErrorCode::Auth,
        "Proton ended Monomail's session. Sign in to Proton again in Settings.",
    )
}

pub fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|e| {
        Error::new(
            ErrorCode::Server,
            format!("Proton sent something unexpected: {e}"),
        )
    })
}

fn check(status: u16, body: &[u8]) -> Result<()> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    Err(api_error(status, body))
}

/// An error for a reply Proton refused, with its message.
pub fn api_error(status: u16, body: &[u8]) -> Error {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let code = value["Code"].as_i64().unwrap_or(0);
    let said = value["Error"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(String::from);
    let message = said.clone().map_or_else(
        || format!("Proton answered {status}."),
        |m| format!("Proton: {m}"),
    );
    match code {
        9001 => {
            let details = &value["Details"];
            let methods: Vec<&str> = details["HumanVerificationMethods"]
                .as_array()
                .map(|m| m.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let check = Verification {
                token: details["HumanVerificationToken"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
                methods: if methods.is_empty() {
                    "captcha".into()
                } else {
                    methods.join(",")
                },
            };
            Error::new(
                ErrorCode::Auth,
                format!(
                    "Proton wants to check that you're a person. Open {} in a browser, \
                     finish the check, then try again.",
                    check.url()
                ),
            )
        }
        8002 => Error::new(ErrorCode::Auth, "Proton says the password is wrong."),
        10013 => signed_out(),
        5001..=5005 => Error::new(
            ErrorCode::Unsupported,
            format!(
                "Proton didn't accept Monomail's built-in client{}. Use Proton Mail Bridge \
                 instead.",
                said.map(|m| format!(" ({m})")).unwrap_or_default()
            ),
        ),
        _ => {
            let kind = match status {
                401 | 403 => ErrorCode::Auth,
                404 => ErrorCode::NotFound,
                400 | 409 | 422 => ErrorCode::Invalid,
                _ => ErrorCode::Server,
            };
            // Proton's "no such message" and "no such label".
            let kind = if matches!(code, 2501 | 15052 | 2061) {
                ErrorCode::NotFound
            } else {
                kind
            };
            Error::new(kind, message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_human_check_names_its_link_and_reads_back() {
        let body = json!({
            "Code": 9001,
            "Error": "Human verification required",
            "Details": {
                "HumanVerificationMethods": ["captcha", "email"],
                "HumanVerificationToken": "tok_123",
            }
        });
        let error = api_error(422, &serde_json::to_vec(&body).unwrap());
        assert_eq!(error.code, ErrorCode::Auth);
        let link = verification_url(&error).unwrap();
        assert_eq!(
            link,
            "https://verify.proton.me/?methods=captcha%2Cemail&token=tok_123"
        );
        assert_eq!(
            Verification::from_url(&link),
            Some(Verification {
                token: "tok_123".into(),
                methods: "captcha,email".into(),
            })
        );
        assert_eq!(Verification::from_url("https://verify.proton.me/"), None);
    }

    #[test]
    fn errors_map_to_codes() {
        let error = |status, code: i64| {
            api_error(
                status,
                &serde_json::to_vec(&json!({ "Code": code, "Error": "x" })).unwrap(),
            )
        };
        assert_eq!(error(422, 8002).code, ErrorCode::Auth);
        assert_eq!(error(400, 10013).code, ErrorCode::Auth);
        assert_eq!(error(400, 5003).code, ErrorCode::Unsupported);
        assert_eq!(error(422, 15052).code, ErrorCode::NotFound);
        assert_eq!(error(429, 2028).code, ErrorCode::Server);
        assert_eq!(api_error(502, b"<html>").code, ErrorCode::Server);
    }

    #[test]
    fn the_app_version_is_monomails_own() {
        let version = app_version();
        assert!(version.contains("-monomail@"), "{version}");
        for theirs in ["web-mail", "ios-mail", "bridge", "android"] {
            assert!(!version.contains(theirs));
        }
    }
}
