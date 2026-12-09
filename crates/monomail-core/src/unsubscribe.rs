//! Leaving a mailing list from its List-Unsubscribe header.

use crate::Result;
use crate::backend::{http, network, server};
use crate::model::{Address, Unsubscribe};

/// What unsubscribing takes.
#[derive(Clone, Debug, PartialEq)]
pub enum How {
    /// Done: the list took a one-click POST.
    Done,
    /// A message to this address, with this subject.
    Mail { to: Address, subject: String },
    /// A page the user has to visit.
    Visit(String),
}

/// Unsubscribes where it can be done here; otherwise says how.
pub fn unsubscribe(with: &Unsubscribe) -> Result<How> {
    match with {
        Unsubscribe::OneClick(url) => {
            // RFC 8058: a POST with this body, no cookies, no redirects.
            let response = http()
                .post(url)
                .content_type("application/x-www-form-urlencoded")
                .send("List-Unsubscribe=One-Click")
                .map_err(network)?;
            if response.status().is_success() || response.status().is_redirection() {
                Ok(How::Done)
            } else {
                Err(server(format!("The list answered {}.", response.status())))
            }
        }
        Unsubscribe::Web(url) => Ok(How::Visit(url.clone())),
        Unsubscribe::Mail(mailto) => Ok(mail(mailto)),
    }
}

fn mail(mailto: &str) -> How {
    let rest = mailto.trim_start_matches("mailto:");
    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
    let subject = url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k.eq_ignore_ascii_case("subject"))
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| "unsubscribe".into());
    let to = url::form_urlencoded::parse(to.as_bytes())
        .next()
        .map(|(k, _)| k.into_owned())
        .unwrap_or_else(|| to.to_string());
    How::Mail {
        to: Address::new(None, &to),
        subject,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mailto_gives_its_address_and_subject() {
        assert_eq!(
            unsubscribe(&Unsubscribe::Mail(
                "mailto:leave@list.org?subject=Remove%20me".into()
            ))
            .unwrap(),
            How::Mail {
                to: Address::new(None, "leave@list.org"),
                subject: "Remove me".into()
            }
        );
    }
}
