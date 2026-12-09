//! Proton Mail Bridge, started for the user. Proton's servers keep mail
//! encrypted and speak no IMAP; Bridge decrypts it on this computer and
//! serves it to mail apps. When an account reads from Bridge and nothing
//! answers on its port, the app opens Bridge hidden in the background, waits
//! for it, and syncs, so Bridge is set up once and never thought of again.

use gpui::App;
use monomail_core::accounts::Protocol;
use monomail_core::service::Mail;
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::time::Duration;

/// Starts Bridge if an account needs it and it isn't running.
pub fn ensure(mail: Arc<Mail>, cx: &mut App) {
    let ports: Vec<u16> = mail
        .accounts()
        .iter()
        .filter_map(|account| match &account.protocol {
            Protocol::Imap { imap, .. } if imap.is_local() => Some(imap.port),
            _ => None,
        })
        .collect();
    if ports.is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let executor = cx.background_executor().clone();
        let timers = executor.clone();
        executor
            .spawn(async move {
                if ports.iter().all(|&port| answers(port)) || !launch() {
                    return;
                }
                // Bridge takes a few seconds to sign in and listen.
                for _ in 0..90 {
                    timers.timer(Duration::from_secs(1)).await;
                    if ports.iter().all(|&port| answers(port)) {
                        mail.sync_now(None);
                        return;
                    }
                }
            })
            .detach();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (ports, cx);
}

/// Whether something listens on this computer's `port`.
#[cfg(target_os = "macos")]
fn answers(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

/// Opens Bridge hidden, without taking the user's focus. False if it isn't
/// installed.
#[cfg(target_os = "macos")]
fn launch() -> bool {
    std::process::Command::new("open")
        .args(["-g", "-j", "-a", "Proton Mail Bridge"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
