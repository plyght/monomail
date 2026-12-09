//! `mm accounts`: list, add, remove.

use crate::cli::{AccountsCommand, AddAccountArgs, PresetArg, SecurityArg};
use crate::ctx::Ctx;
use crate::error::{CliError, Kind, Result};
use crate::output::{self, Mode, field, json_line};
use crate::shapes::AccountOut;
use crate::term::{self, Spinner};
use monomail_core::accounts::{self, Account, Auth, Preset, Protocol, Security, Server};
use monomail_core::model::AccountId;
use monomail_core::oauth;
use std::io::Read;
use std::time::Duration;

pub fn run(ctx: &mut Ctx, command: Option<AccountsCommand>) -> Result<()> {
    match command.unwrap_or(AccountsCommand::List) {
        AccountsCommand::List => list(ctx),
        AccountsCommand::Add(args) => add(ctx, args),
        AccountsCommand::Remove { account, force } => remove(ctx, &account, force),
    }
}

fn list(ctx: &mut Ctx) -> Result<()> {
    let mail = ctx.mail()?;
    let accounts = mail.accounts();
    match ctx.mode {
        Mode::Json => {
            for account in &accounts {
                json_line(&AccountOut::of(account));
            }
        }
        Mode::Plain => {
            for a in &accounts {
                let out = AccountOut::of(a);
                println!(
                    "{}\t{}\t{}\t{}",
                    field(&out.id.0),
                    field(&out.email),
                    field(&out.label),
                    out.protocol
                );
            }
        }
        Mode::Human => {
            if accounts.is_empty() {
                println!("No accounts yet.");
                println!(
                    "{}",
                    ctx.style
                        .dim("Add one with `mm accounts add you@example.com`.")
                );
                return Ok(());
            }
            let aliases = &ctx.config.aliases;
            let rows: Vec<Vec<String>> = accounts
                .iter()
                .map(|a| {
                    let named: Vec<&str> = aliases
                        .iter()
                        .filter(|(_, t)| {
                            t.as_str() == a.id.0
                                || t.eq_ignore_ascii_case(&a.email)
                                || t.eq_ignore_ascii_case(&a.label)
                        })
                        .map(|(alias, _)| alias.as_str())
                        .collect();
                    vec![
                        ctx.style.bold(&output::clean(&a.id.0, false)),
                        output::clean(&a.email, false),
                        output::clean(&a.label, false),
                        monomail_core::service::Mail::protocol_name(a).to_string(),
                        ctx.style.dim(&named.join(", ")),
                    ]
                })
                .collect();
            print!(
                "{}",
                output::table(
                    ctx.style,
                    &["ID", "ADDRESS", "LABEL", "KIND", "ALIASES"],
                    &rows
                )
            );
        }
    }
    Ok(())
}

fn parse_server(text: &str, default_port: u16) -> Result<(String, u16)> {
    match text.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => {
            let port = port
                .parse()
                .map_err(|_| CliError::usage(format!("\"{port}\" isn't a port.")))?;
            Ok((host.to_string(), port))
        }
        _ => Ok((text.to_string(), default_port)),
    }
}

fn security(arg: Option<SecurityArg>, port: u16, implicit_tls: u16) -> Security {
    match arg {
        Some(SecurityArg::Tls) => Security::Tls,
        Some(SecurityArg::Starttls) => Security::StartTls,
        Some(SecurityArg::Plain) => Security::Plain,
        None if port == implicit_tls => Security::Tls,
        None => Security::StartTls,
    }
}

/// The servers and sign-in for an account being added.
pub fn settings_for(args: &AddAccountArgs, email: &str) -> Result<(Protocol, Auth, &'static str)> {
    if let Some(url) = &args.jmap {
        return Ok((
            Protocol::Jmap {
                session_url: url.clone(),
            },
            Auth::Password,
            "JMAP",
        ));
    }
    if args.imap.is_some() || args.smtp.is_some() || args.preset == Some(PresetArg::Other) {
        let (Some(imap), Some(smtp)) = (&args.imap, &args.smtp) else {
            return Err(
                CliError::usage("Your own servers need both --imap and --smtp.")
                    .hint("For example: --imap mail.example.com --smtp mail.example.com:587"),
            );
        };
        let (imap_host, imap_port) = parse_server(imap, 993)?;
        let (smtp_host, smtp_port) = parse_server(smtp, 587)?;
        let imap_security = match args.imap_security {
            None if imap_port == 143 => Security::StartTls,
            arg => security(arg, imap_port, 993),
        };
        return Ok((
            Protocol::Imap {
                imap: Server::new(&imap_host, imap_port, imap_security),
                smtp: Server::new(
                    &smtp_host,
                    smtp_port,
                    security(args.smtp_security, smtp_port, 465),
                ),
                login: args.login.clone(),
            },
            Auth::Password,
            "Mail",
        ));
    }
    let preset = match args.preset {
        Some(PresetArg::GmailImap) => {
            return Ok((accounts::gmail_imap(), Auth::Password, "Gmail"));
        }
        Some(PresetArg::Icloud) => Preset::Icloud,
        Some(PresetArg::Gmail) => Preset::Gmail,
        Some(PresetArg::Outlook) => Preset::Outlook,
        Some(PresetArg::Yahoo) => Preset::Yahoo,
        Some(PresetArg::Fastmail) => Preset::Fastmail,
        Some(PresetArg::Proton) => Preset::Proton,
        Some(PresetArg::ProtonApi) => Preset::ProtonApi,
        Some(PresetArg::Other) => Preset::Other,
        None => Preset::for_email(email),
    };
    let Some((mut protocol, auth)) = preset.settings(email) else {
        return Err(CliError::usage(format!(
            "mm doesn't know {}'s servers.",
            email.rsplit('@').next().unwrap_or(email)
        ))
        .hint("Name them with --imap HOST[:PORT] and --smtp HOST[:PORT], or pick a --preset."));
    };
    if let (Protocol::Imap { login, .. }, Some(user)) = (&mut protocol, &args.login) {
        *login = Some(user.clone());
    }
    let provider = match preset {
        Preset::ProtonApi => preset.label(),
        _ => preset.name(),
    };
    Ok((protocol, auth, provider))
}

fn add(ctx: &mut Ctx, args: AddAccountArgs) -> Result<()> {
    let email = match args.email.clone() {
        Some(email) => email,
        None if ctx.interactive => {
            term::ask("Address").ok_or_else(|| CliError::usage("No address was given."))?
        }
        None => {
            return Err(CliError::usage(
                "Give the address: mm accounts add you@example.com.",
            ));
        }
    };
    if !monomail_core::compose::valid_email(&email) {
        return Err(CliError::usage(format!(
            "\"{email}\" isn't an email address."
        )));
    }
    let (protocol, auth, provider) = settings_for(&args, &email)?;
    let name = match &args.name {
        Some(name) => name.clone(),
        None if ctx.interactive => {
            term::ask("Your name, as people see it (enter to skip)").unwrap_or_default()
        }
        None => String::new(),
    };
    let name = if name.is_empty() {
        email.split('@').next().unwrap_or(&email).to_string()
    } else {
        name
    };
    let account = Account {
        id: AccountId(String::new()),
        label: args.label.clone().unwrap_or_else(|| provider.to_string()),
        name,
        email: email.clone(),
        aliases: vec![],
        protocol,
        auth,
        color: None,
        signature: None,
        keep_days: None,
    };
    let mail = ctx.connect_now("Adding an account")?;
    if matches!(account.protocol, Protocol::ProtonApi { .. }) {
        let added = add_proton(ctx, &mail, account, &args)?;
        return announce(ctx, &added);
    }
    let secret = match auth {
        Auth::OAuth(provider) => {
            if !ctx.interactive {
                return Err(CliError::usage(
                    "Signing in with OAuth needs a browser and a terminal.",
                )
                .hint("Run it in a terminal, or use an app password (--preset gmail-imap)."));
            }
            let pending = oauth::begin(provider, Some(&email)).map_err(|e| {
                CliError::from(e)
                    .hint("Or add it with an app password: --preset gmail-imap for Gmail.")
            })?;
            eprintln!(
                "Sign in in your browser. If it didn't open, visit:\n  {}",
                pending.url()
            );
            open_browser(pending.url());
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(pending.finish(Duration::from_secs(300)));
            });
            let mut spinner = Spinner::new(ctx.progress);
            loop {
                spinner.tick("Waiting for the browser…");
                match finished.recv_timeout(Duration::from_millis(100)) {
                    Ok(tokens) => break tokens?.refresh,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => return Err(CliError::failed("The sign-in stopped.")),
                }
            }
        }
        Auth::Password => password(ctx, &args, &email)?,
    };
    let mut spinner = Spinner::new(ctx.progress);
    spinner.tick(&format!("Connecting to {email}…"));
    let added = mail.add_account(account, &secret);
    spinner.clear();
    let added = added.map_err(|e| {
        let kind = e.code;
        let error = CliError::from(e);
        if kind == monomail_core::ErrorCode::Auth {
            error.hint(Preset::for_email(&email).hint())
        } else {
            error
        }
    })?;
    announce(ctx, &added)
}

fn announce(ctx: &Ctx, added: &Account) -> Result<()> {
    match ctx.mode {
        Mode::Json => json_line(&AccountOut::of(added)),
        Mode::Plain => println!("{}", field(&added.id.0)),
        Mode::Human => {
            println!(
                "{} Added {} as {}.",
                ctx.style.green("✓"),
                output::clean(&added.email, false),
                ctx.style.bold(&added.id.0)
            );
            println!("{}", ctx.style.dim("Fetch its mail with `mm sync`."));
        }
    }
    Ok(())
}

/// Signs in to Proton's API directly, asking for whatever else Proton wants
/// (a 2FA code, the mailbox password, a human check) when there's a terminal.
fn add_proton(
    ctx: &Ctx,
    mail: &monomail_core::service::Mail,
    account: Account,
    args: &AddAccountArgs,
) -> Result<Account> {
    use monomail_core::backend::proton::{SignIn, Wanted};
    let email = account.email.clone();
    let mut form = SignIn {
        totp: args.totp.clone(),
        verified: args.verified.clone(),
        ..SignIn::default()
    };
    if args.password_stdin {
        // The first line is the password; a second, the mailbox password.
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
        form.password = lines.next().unwrap_or_default().to_string();
        form.mailbox_password = lines.next().filter(|l| !l.is_empty()).map(str::to_string);
        if form.password.is_empty() {
            return Err(CliError::usage("stdin had no password."));
        }
    } else {
        form.password = password(ctx, args, &email)?;
    }
    loop {
        let mut spinner = Spinner::new(ctx.progress);
        spinner.tick(&format!("Signing in to Proton as {email}…"));
        let added = mail.add_proton_account(account.clone(), &form);
        spinner.clear();
        let error = match added {
            Ok(added) => return Ok(added),
            Err(error) => error,
        };
        let wanted = Wanted::of(&error);
        if !ctx.interactive {
            let hint = match wanted {
                Some(Wanted::Code) => "Give the code from your authenticator app with --totp.",
                Some(Wanted::MailboxPassword) => {
                    "Pipe the mailbox password in as a second line with --password-stdin."
                }
                Some(Wanted::HumanCheck(_)) => {
                    "Open the link, finish the check, then run it again with --verified LINK."
                }
                None => Preset::ProtonApi.hint(),
            };
            return Err(CliError::from(error).hint(hint));
        }
        match wanted {
            Some(Wanted::Code) => {
                form.totp = Some(
                    term::ask("Code from your authenticator app")
                        .ok_or_else(|| CliError::new(Kind::Declined, "No code was given."))?,
                );
            }
            Some(Wanted::MailboxPassword) => {
                form.mailbox_password = Some(
                    term::ask_secret(&format!("Mailbox password for {email}")).ok_or_else(
                        || CliError::new(Kind::Declined, "No mailbox password was given."),
                    )?,
                );
            }
            Some(Wanted::HumanCheck(link)) => {
                eprintln!("Proton wants to check you're human. Do it in your browser:\n  {link}");
                open_browser(&link);
                eprint!("Press enter once you're done: ");
                std::io::stdin().read_line(&mut String::new())?;
                form.verified = Some(link);
            }
            None => return Err(CliError::from(error).hint(Preset::ProtonApi.hint())),
        }
    }
}

fn password(ctx: &Ctx, args: &AddAccountArgs, email: &str) -> Result<String> {
    if args.password_stdin {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        let text = text.trim_end_matches(['\r', '\n']).to_string();
        if text.is_empty() {
            return Err(CliError::usage("stdin had no password."));
        }
        return Ok(text);
    }
    if !ctx.interactive {
        return Err(
            CliError::usage("mm needs the password, and can't ask here.")
                .hint("Pipe it in with --password-stdin."),
        );
    }
    let hint = Preset::for_email(email).hint();
    let preset_hint = match args.preset {
        Some(PresetArg::Proton) => Preset::Proton.hint(),
        Some(PresetArg::ProtonApi) => Preset::ProtonApi.hint(),
        _ => hint,
    };
    eprintln!("{}", ctx.style.dim(preset_hint));
    term::ask_secret(&format!("Password for {email}"))
        .ok_or_else(|| CliError::new(Kind::Declined, "No password was given."))
}

fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn remove(ctx: &mut Ctx, name: &str, force: bool) -> Result<()> {
    let mail = ctx.mail()?;
    let account = ctx.find_account(&mail, name)?;
    ctx.confirm(
        &format!(
            "Remove {} and delete its mail from this computer? The server keeps it.",
            account.email
        ),
        force,
    )?;
    // Forgetting the password reaches the keychain, which only an opened
    // (not offline) Mail holds.
    let mail = ctx.connect_now("Removing an account")?;
    mail.remove_account(&account.id)?;
    match ctx.mode {
        Mode::Json => json_line(&serde_json::json!({ "removed": account.id })),
        Mode::Plain => println!("{}", field(&account.id.0)),
        Mode::Human => println!(
            "{} Removed {}. Its mail is still on the server.",
            ctx.style.green("✓"),
            output::clean(&account.email, false)
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(email: &str) -> AddAccountArgs {
        AddAccountArgs {
            email: Some(email.into()),
            preset: None,
            name: None,
            label: None,
            imap: None,
            smtp: None,
            imap_security: None,
            smtp_security: None,
            login: None,
            jmap: None,
            password_stdin: false,
            totp: None,
            verified: None,
        }
    }

    #[test]
    fn proton_api_is_asked_for_by_name() {
        let mut a = args("jo@proton.me");
        a.preset = Some(PresetArg::ProtonApi);
        let (protocol, auth, label) = settings_for(&a, "jo@proton.me").unwrap();
        assert_eq!(protocol, Protocol::ProtonApi { api: None });
        assert_eq!((auth, label), (Auth::Password, "Proton"));
        // Without the preset, Proton addresses still go through the Bridge.
        let (protocol, _, _) = settings_for(&args("jo@proton.me"), "jo@proton.me").unwrap();
        assert!(matches!(protocol, Protocol::Imap { .. }));
    }

    #[test]
    fn proton_goes_through_the_bridge() {
        let mut a = args("jo@proton.me");
        a.preset = Some(PresetArg::Proton);
        let (protocol, auth, _) = settings_for(&a, "jo@proton.me").unwrap();
        let Protocol::Imap { imap, smtp, .. } = protocol else {
            panic!("the bridge speaks IMAP");
        };
        assert_eq!(
            (imap.host.as_str(), imap.port, imap.security),
            ("127.0.0.1", 1143, Security::StartTls)
        );
        assert_eq!(
            (smtp.host.as_str(), smtp.port, smtp.security),
            ("127.0.0.1", 1025, Security::StartTls)
        );
        assert_eq!(auth, Auth::Password);
    }

    #[test]
    fn own_servers_take_ports_and_guess_security() {
        let mut a = args("jo@example.com");
        a.imap = Some("mail.example.com".into());
        a.smtp = Some("mail.example.com:465".into());
        let (protocol, _, _) = settings_for(&a, "jo@example.com").unwrap();
        let Protocol::Imap { imap, smtp, .. } = protocol else {
            panic!("IMAP");
        };
        assert_eq!((imap.port, imap.security), (993, Security::Tls));
        assert_eq!((smtp.port, smtp.security), (465, Security::Tls));
        a.smtp = None;
        assert!(settings_for(&a, "jo@example.com").is_err());
        assert!(settings_for(&args("jo@example.com"), "jo@example.com").is_err());
        assert!(settings_for(&args("jo@icloud.com"), "jo@icloud.com").is_ok());
    }
}
