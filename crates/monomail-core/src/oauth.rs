//! OAuth 2 for Gmail and Outlook: the installed-app flow with PKCE, which
//! opens the provider's sign-in page in the browser and hears its answer on a
//! loopback port. Monomail ships no client ids of its own: set
//! `MONOMAIL_GOOGLE_CLIENT_ID` (and `_SECRET`, which Google's desktop clients
//! have but don't keep secret) or `MONOMAIL_MICROSOFT_CLIENT_ID`, at build
//! time or run time, or put them in `oauth.json` in the support folder.

use crate::accounts::OAuthProvider;
use crate::backend::{http, network};
use crate::{Error, ErrorCode, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

struct Endpoints {
    auth: &'static str,
    token: &'static str,
    scopes: &'static str,
}

fn endpoints(provider: OAuthProvider) -> Endpoints {
    match provider {
        OAuthProvider::Google => Endpoints {
            auth: "https://accounts.google.com/o/oauth2/v2/auth",
            token: "https://oauth2.googleapis.com/token",
            scopes: "https://mail.google.com/ openid email profile",
        },
        OAuthProvider::Microsoft => Endpoints {
            auth: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            token: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            scopes: "offline_access openid email profile https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send",
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientId {
    pub id: String,
    pub secret: Option<String>,
}

#[derive(Default, Deserialize)]
struct Saved {
    google_client_id: Option<String>,
    google_client_secret: Option<String>,
    microsoft_client_id: Option<String>,
}

/// The client id to sign in with, if one is configured.
pub fn client(provider: OAuthProvider) -> Option<ClientId> {
    let saved: Saved = crate::support_dir()
        .and_then(|dir| std::fs::read(dir.join("oauth.json")).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let env = |name: &str, built: Option<&'static str>| {
        std::env::var(name)
            .ok()
            .or(built.map(String::from))
            .filter(|v| !v.is_empty())
    };
    match provider {
        OAuthProvider::Google => Some(ClientId {
            id: env(
                "MONOMAIL_GOOGLE_CLIENT_ID",
                option_env!("MONOMAIL_GOOGLE_CLIENT_ID"),
            )
            .or(saved.google_client_id)?,
            secret: env(
                "MONOMAIL_GOOGLE_CLIENT_SECRET",
                option_env!("MONOMAIL_GOOGLE_CLIENT_SECRET"),
            )
            .or(saved.google_client_secret),
        }),
        OAuthProvider::Microsoft => Some(ClientId {
            id: env(
                "MONOMAIL_MICROSOFT_CLIENT_ID",
                option_env!("MONOMAIL_MICROSOFT_CLIENT_ID"),
            )
            .or(saved.microsoft_client_id)?,
            secret: None,
        }),
    }
}

fn not_configured(provider: OAuthProvider) -> Error {
    let name = match provider {
        OAuthProvider::Google => "Google",
        OAuthProvider::Microsoft => "Microsoft",
    };
    Error::new(
        ErrorCode::Unsupported,
        format!(
            "Signing in with {name} needs an OAuth client id. Set it in Settings › Accounts, or use an app password."
        ),
    )
}

/// What a finished sign-in gives.
#[derive(Clone, Debug)]
pub struct Tokens {
    pub refresh: String,
    pub access: String,
    /// The address that signed in, when the provider says.
    pub email: Option<String>,
    pub name: Option<String>,
}

/// A sign-in waiting for the browser to come back.
pub struct Pending {
    provider: OAuthProvider,
    client: ClientId,
    listener: TcpListener,
    redirect: String,
    verifier: String,
    state: String,
    url: String,
}

fn random_token() -> String {
    let bytes: [u8; 32] = rand::random();
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Starts a sign-in: open [`Pending::url`] in the browser, then
/// [`Pending::finish`].
pub fn begin(provider: OAuthProvider, login_hint: Option<&str>) -> Result<Pending> {
    let client = client(provider).ok_or_else(|| not_configured(provider))?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(network)?;
    let port = listener.local_addr().map_err(network)?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let verifier = random_token();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token();
    let e = endpoints(provider);
    let mut url = url::Url::parse(e.auth).map_err(|e| Error::invalid(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("client_id", &client.id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("response_type", "code")
        .append_pair("scope", e.scopes)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");
    if let Some(hint) = login_hint {
        url.query_pairs_mut().append_pair("login_hint", hint);
    }
    Ok(Pending {
        provider,
        client,
        listener,
        redirect,
        verifier,
        state,
        url: url.into(),
    })
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    id_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

impl Pending {
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits for the browser's redirect, up to `timeout`, and trades its code
    /// for tokens.
    pub fn finish(self, timeout: Duration) -> Result<Tokens> {
        let code = self.receive(timeout)?;
        let e = endpoints(self.provider);
        let mut form = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code),
            ("redirect_uri", self.redirect.clone()),
            ("client_id", self.client.id.clone()),
            ("code_verifier", self.verifier.clone()),
        ];
        if let Some(secret) = &self.client.secret {
            form.push(("client_secret", secret.clone()));
        }
        let reply = post_form(e.token, &form)?;
        let access = reply
            .access_token
            .ok_or_else(|| auth_error(&reply.error, &reply.error_description))?;
        let refresh = reply
            .refresh_token
            .ok_or_else(|| Error::new(ErrorCode::Auth, "The provider gave no refresh token."))?;
        let claims = reply
            .id_token
            .as_deref()
            .and_then(id_claims)
            .unwrap_or_default();
        remember(&refresh, &access, reply.expires_in);
        Ok(Tokens {
            refresh,
            access,
            email: claims.email.or(claims.preferred_username),
            name: claims.name,
        })
    }

    fn receive(&self, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        self.listener.set_nonblocking(true).map_err(network)?;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(code) = self.answer(stream)? {
                        return Ok(code);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() > deadline {
                        return Err(Error::new(ErrorCode::Auth, "Sign-in timed out."));
                    }
                    #[expect(
                        clippy::disallowed_methods,
                        reason = "waits on the browser's redirect, off the UI thread"
                    )]
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(network(e)),
            }
        }
    }

    /// Reads one request; a favicon or stray request answers None.
    fn answer(&self, mut stream: TcpStream) -> Result<Option<String>> {
        stream.set_nonblocking(false).map_err(network)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(network)?;
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .map_err(network)?;
        let path = line.split_whitespace().nth(1).unwrap_or("/");
        let query: HashMap<String, String> = url::Url::parse(&format!("http://localhost{path}"))
            .map(|u| u.query_pairs().into_owned().collect())
            .unwrap_or_default();
        let (status, body, result) = if query.get("state") != Some(&self.state) {
            (
                "400 Bad Request",
                "This page isn't part of a Monomail sign-in.",
                Ok(None),
            )
        } else if let Some(code) = query.get("code") {
            (
                "200 OK",
                "Signed in. You can close this tab and go back to Monomail.",
                Ok(Some(code.clone())),
            )
        } else {
            let error = query
                .get("error")
                .cloned()
                .unwrap_or_else(|| "cancelled".into());
            (
                "200 OK",
                "Sign-in didn't finish. You can close this tab.",
                Err(Error::new(
                    ErrorCode::Auth,
                    format!("Sign-in failed: {error}"),
                )),
            )
        };
        let page = format!(
            "<!doctype html><meta charset=utf-8><title>Monomail</title><body style=\"font:15px system-ui;padding:3em\">{body}</body>"
        );
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        result
    }
}

fn auth_error(error: &Option<String>, description: &Option<String>) -> Error {
    Error::new(
        ErrorCode::Auth,
        description
            .clone()
            .or_else(|| error.clone())
            .unwrap_or_else(|| "The provider refused the sign-in.".into()),
    )
}

fn post_form(url: &str, form: &[(&str, String)]) -> Result<TokenReply> {
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut response = http().post(url).send_form(pairs).map_err(network)?;
    response
        .body_mut()
        .read_json::<TokenReply>()
        .map_err(network)
}

#[derive(Default, Deserialize)]
struct Claims {
    email: Option<String>,
    preferred_username: Option<String>,
    name: Option<String>,
}

/// The claims in an ID token. It came straight from the token endpoint over
/// TLS, so its signature needn't be checked to read who signed in.
fn id_claims(token: &str) -> Option<Claims> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Access tokens by refresh token, until they expire.
static CACHE: Mutex<Vec<(String, String, Instant)>> = Mutex::new(Vec::new());

fn remember(refresh: &str, access: &str, expires_in: Option<u64>) {
    let until =
        Instant::now() + Duration::from_secs(expires_in.unwrap_or(3600).saturating_sub(120));
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.retain(|(r, ..)| r != refresh);
    cache.push((refresh.into(), access.into(), until));
}

/// A fresh access token for a refresh token.
pub fn access_token(provider: OAuthProvider, refresh: &str) -> Result<String> {
    if let Some((_, access, _)) = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(r, _, until)| r == refresh && *until > Instant::now())
    {
        return Ok(access.clone());
    }
    let client = client(provider).ok_or_else(|| not_configured(provider))?;
    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh.to_string()),
        ("client_id", client.id),
    ];
    if let Some(secret) = client.secret {
        form.push(("client_secret", secret));
    }
    let reply = post_form(endpoints(provider).token, &form)?;
    let access = reply
        .access_token
        .ok_or_else(|| auth_error(&reply.error, &reply.error_description))?;
    remember(refresh, &access, reply.expires_in);
    Ok(access)
}

/// The SASL XOAUTH2 string IMAP and SMTP take.
pub fn xoauth2(user: &str, access: &str) -> String {
    format!("user={user}\x01auth=Bearer {access}\x01\x01")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_tokens_claims_are_read() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"email":"a@b.com","name":"A B"}"#);
        let claims = id_claims(&format!("h.{payload}.s")).unwrap();
        assert_eq!(claims.email.as_deref(), Some("a@b.com"));
        assert_eq!(claims.name.as_deref(), Some("A B"));
    }
}
