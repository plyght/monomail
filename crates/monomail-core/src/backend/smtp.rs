//! Sending over SMTP submission, for IMAP accounts.

use super::{Credential, network};
use crate::accounts::{Security, Server};
use crate::store::Envelope;
use crate::{Error, ErrorCode, Result};
use lettre::address::Envelope as SmtpEnvelope;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{SmtpTransport, Transport};
use std::time::Duration;

/// Sends `raw` through `server`, signing in as `user`.
pub fn send(
    server: &Server,
    user: &str,
    credential: &Credential,
    raw: &[u8],
    envelope: &Envelope,
) -> Result<()> {
    let tls = TlsParameters::builder(server.host.clone())
        // A bridge on this computer, such as Proton's, signs with its own
        // certificate; nothing leaves the machine.
        .dangerous_accept_invalid_certs(server.is_local())
        .build()
        .map_err(network)?;
    let builder = SmtpTransport::builder_dangerous(&server.host)
        .port(server.port)
        .timeout(Some(Duration::from_secs(60)))
        .tls(match server.security {
            Security::Tls => Tls::Wrapper(tls),
            Security::StartTls => Tls::Required(tls),
            Security::Plain => Tls::None,
        });
    let builder = match credential {
        Credential::Password(password) => builder
            .credentials(Credentials::new(user.into(), password.clone()))
            .authentication(vec![Mechanism::Plain, Mechanism::Login]),
        Credential::Bearer(token) => builder
            .credentials(Credentials::new(user.into(), token.clone()))
            .authentication(vec![Mechanism::Xoauth2]),
    };
    let parse = |a: &str| {
        a.parse()
            .map_err(|_| Error::invalid(format!("“{a}” isn't an email address.")))
    };
    let to = envelope
        .to
        .iter()
        .map(|a| parse(a))
        .collect::<Result<Vec<_>>>()?;
    let envelope = SmtpEnvelope::new(Some(parse(&envelope.from)?), to)
        .map_err(|e| Error::invalid(e.to_string()))?;
    builder.build().send_raw(&envelope, raw).map_err(|e| {
        let text = e.to_string();
        if e.is_permanent() && (text.contains("535") || text.to_lowercase().contains("auth")) {
            Error::new(
                ErrorCode::Auth,
                format!("The mail server refused the sign-in: {text}"),
            )
        } else if e.is_permanent() {
            Error::new(
                ErrorCode::Server,
                format!("The mail server refused the message: {text}"),
            )
        } else {
            network(text)
        }
    })?;
    Ok(())
}
