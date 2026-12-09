//! Settings, as a sheet over the window: accounts, how mail behaves and
//! looks, rules, and connecting agents.

use crate::commands::{Cancel, Confirm};
mod appearance;

use crate::preferences::{self, Preferences};
use crate::text_field::{self, TextField};
use crate::theme::{self, ButtonLook, content};
use appearance::Slider;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, MouseButton,
    SharedString, Window, div, prelude::*, px,
};
use monomail_core::accounts::{
    self, Account, Auth, OAuthProvider, Preset, Protocol, Security, Server,
};
use monomail_core::model::AccountId;
use monomail_core::oauth;
use monomail_core::rules::{Condition, Field, Rule, Test, Then};
use monomail_core::service::Mail;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub enum SettingsEvent {
    Close,
    /// Accounts or how the list reads changed.
    Changed,
}

impl EventEmitter<SettingsEvent> for Settings {}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Accounts,
    General,
    Appearance,
    Rules,
    Agents,
}

/// Adding an account.
struct Adding {
    preset: Preset,
    /// Gmail over IMAP with an app password, rather than Google's sign-in.
    app_password: bool,
    name: Entity<TextField>,
    email: Entity<TextField>,
    password: Entity<TextField>,
    imap: Entity<TextField>,
    smtp: Entity<TextField>,
    /// Proton Mail Bridge's servers, filled in as Bridge sets them up.
    bridge_imap: Entity<TextField>,
    bridge_smtp: Entity<TextField>,
    /// Bridge's SMTP password, where it shows one apart from IMAP's.
    bridge_smtp_password: Entity<TextField>,
    /// The extra sign-in steps of Proton's built-in (experimental) backend.
    proton: ProtonSignIn,
    busy: bool,
    error: Option<String>,
}

/// What Proton's built-in backend may ask for beyond the password.
struct ProtonSignIn {
    /// The second password, for accounts in two-password mode.
    mailbox_password: Entity<TextField>,
    /// A code from an authenticator app.
    totp: Entity<TextField>,
    /// The human check Proton asked for, to open and then retry with.
    check: Option<String>,
}

impl ProtonSignIn {
    fn new(cx: &mut Context<Settings>) -> Self {
        let masked = |label, placeholder, cx: &mut Context<Settings>| {
            cx.new(|cx| {
                TextField::new(label, placeholder, cx)
                    .with_font_size(theme::TEXT_BODY)
                    .masked()
            })
        };
        ProtonSignIn {
            mailbox_password: masked(
                "Mailbox password",
                "Only if your account has two passwords",
                cx,
            ),
            totp: masked("2FA code", "Only if you use two-factor sign-in", cx),
            check: None,
        }
    }

    fn form(&self, password: String, cx: &App) -> monomail_core::backend::proton::SignIn {
        let text = |f: &Entity<TextField>| {
            let text = f.read(cx).text().trim().to_string();
            (!text.is_empty()).then_some(text)
        };
        monomail_core::backend::proton::SignIn {
            password,
            // Passwords are taken as typed, spaces and all.
            mailbox_password: Some(self.mailbox_password.read(cx).text().to_string())
                .filter(|p| !p.is_empty()),
            totp: text(&self.totp),
            verified: self.check.clone(),
        }
    }
}

pub struct Settings {
    focus: FocusHandle,
    mail: Arc<Mail>,
    page: Page,
    accounts: Vec<Account>,
    adding: Option<Adding>,
    /// The account whose signature is being edited, and the field.
    signature: Option<(AccountId, Entity<TextField>)>,
    /// Removing asks twice: this one was asked once.
    removing: Option<AccountId>,
    rule_field: Field,
    rule_then: usize,
    rule_value: Entity<TextField>,
    rule_target: Entity<TextField>,
    /// Where each slider's track was last drawn, for dragging its knob.
    tracks: Rc<RefCell<HashMap<Slider, gpui::Bounds<gpui::Pixels>>>>,
    /// The slider whose knob is held.
    dragging: Option<Slider>,
}

impl Focusable for Settings {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Where Proton Mail Bridge listens unless its settings were changed.
const BRIDGE_IMAP: &str = "127.0.0.1:1143";
const BRIDGE_SMTP: &str = "127.0.0.1:1025";

/// A field with `text` already in it.
fn filled(
    label: &'static str,
    text: &'static str,
    cx: &mut Context<Settings>,
) -> Entity<TextField> {
    cx.new(|cx| {
        let mut field = TextField::new(label, text, cx).with_font_size(theme::TEXT_BODY);
        field.set_text(text, text.len()..text.len(), cx);
        field
    })
}

fn field(
    label: &'static str,
    placeholder: &'static str,
    cx: &mut Context<Settings>,
) -> Entity<TextField> {
    cx.new(|cx| TextField::new(label, placeholder, cx).with_font_size(theme::TEXT_BODY))
}

impl Settings {
    /// Turns to the Appearance page.
    pub fn show_appearance(&mut self, cx: &mut Context<Self>) {
        self.adding = None;
        self.page = Page::Appearance;
        cx.notify();
    }

    pub fn new(
        mail: Arc<Mail>,
        adding: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let accounts = mail.accounts();
        let mut this = Self {
            focus: cx.focus_handle(),
            mail,
            page: Page::Accounts,
            accounts,
            adding: None,
            signature: None,
            removing: None,
            rule_field: Field::From,
            rule_then: 0,
            rule_value: field("Text", "Text to look for", cx),
            rule_target: field("Mailbox", "Mailbox or label", cx),
            tracks: Rc::default(),
            dragging: None,
        };
        if adding {
            this.start_adding(cx);
        }
        this
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.adding {
            Some(adding) => window.focus(&adding.email.focus_handle(cx), cx),
            None => window.focus(&self.focus, cx),
        }
    }

    fn start_adding(&mut self, cx: &mut Context<Self>) {
        let email = field("Email", "you@example.com", cx);
        cx.subscribe(&email, |this, field, _: &text_field::Changed, cx| {
            let typed = field.read(cx).text().to_string();
            if let Some(adding) = this.adding.as_mut()
                && typed.contains('@')
            {
                let guess = Preset::for_email(&typed);
                if guess != Preset::Other {
                    adding.preset = guess;
                }
            }
            cx.notify();
        })
        .detach();
        let password = cx.new(|cx| {
            TextField::new("Password", "App password", cx)
                .with_font_size(theme::TEXT_BODY)
                .masked()
        });
        self.adding = Some(Adding {
            preset: Preset::Icloud,
            app_password: false,
            name: field("Name", "Your name", cx),
            email,
            password,
            imap: field("IMAP server", "imap.example.com:993", cx),
            smtp: field("SMTP server", "smtp.example.com:587", cx),
            bridge_imap: filled("IMAP server", BRIDGE_IMAP, cx),
            bridge_smtp: filled("SMTP server", BRIDGE_SMTP, cx),
            bridge_smtp_password: cx.new(|cx| {
                TextField::new("SMTP password", "Only if Bridge shows a different one", cx)
                    .with_font_size(theme::TEXT_BODY)
                    .masked()
            }),
            proton: ProtonSignIn::new(cx),
            busy: false,
            error: None,
        });
        self.page = Page::Accounts;
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::Close);
    }

    /// The account the form describes, and the password typed, if any.
    fn account_from_form(&self, cx: &App) -> Result<(Account, Option<String>), String> {
        let adding = self.adding.as_ref().ok_or("Nothing to add.")?;
        let email = adding.email.read(cx).text().trim().to_string();
        if !monomail_core::compose::valid_email(&email) {
            return Err("Type your email address.".into());
        }
        let name = adding.name.read(cx).text().trim().to_string();
        let password = adding.password.read(cx).text().to_string();
        let (protocol, auth) = match adding.preset {
            Preset::Gmail if adding.app_password => (accounts::gmail_imap(), Auth::Password),
            // One Bridge login serves both of its servers.
            Preset::Proton => {
                let imap = server(adding.bridge_imap.read(cx).text(), 1143)
                    .ok_or("Type Bridge's IMAP server, as Bridge shows it.")?;
                let smtp = server(adding.bridge_smtp.read(cx).text(), 1025)
                    .ok_or("Type Bridge's SMTP server, as Bridge shows it.")?;
                (
                    Protocol::Imap {
                        imap,
                        smtp,
                        login: None,
                    },
                    Auth::Password,
                )
            }
            Preset::Other => {
                let imap = server(adding.imap.read(cx).text(), 993)
                    .ok_or("Type the IMAP server, such as imap.example.com.")?;
                let smtp = server(adding.smtp.read(cx).text(), 587)
                    .ok_or("Type the SMTP server, such as smtp.example.com.")?;
                (
                    Protocol::Imap {
                        imap,
                        smtp,
                        login: None,
                    },
                    Auth::Password,
                )
            }
            preset => preset
                .settings(&email)
                .ok_or("That provider needs its servers.")?,
        };
        let password = match auth {
            Auth::Password if password.is_empty() => return Err("Type the password.".into()),
            Auth::Password => Some(password),
            Auth::OAuth(_) => None,
        };
        let label = match adding.preset {
            Preset::Other => email.clone(),
            Preset::ProtonApi => Preset::ProtonApi.label().to_string(),
            preset => preset.name().replace(" Mail", ""),
        };
        Ok((
            Account {
                id: AccountId(String::new()),
                label,
                name: if name.is_empty() {
                    email.split('@').next().unwrap_or("").to_string()
                } else {
                    name
                },
                email,
                aliases: Vec::new(),
                protocol,
                auth,
                color: None,
                signature: None,
                keep_days: None,
            },
            password,
        ))
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let (account, password) = match self.account_from_form(cx) {
            Ok(found) => found,
            Err(e) => {
                if let Some(adding) = self.adding.as_mut() {
                    adding.error = Some(e);
                }
                return cx.notify();
            }
        };
        if let Some(adding) = self.adding.as_mut() {
            adding.busy = true;
            adding.error = None;
        }
        cx.notify();
        let mail = self.mail.clone();
        let smtp_password = self
            .adding
            .as_ref()
            .filter(|a| a.preset == Preset::Proton)
            .map(|a| a.bridge_smtp_password.read(cx).text().to_string());
        let proton = self
            .adding
            .as_ref()
            .filter(|a| a.preset == Preset::ProtonApi)
            .map(|a| a.proton.form(password.clone().unwrap_or_default(), cx));
        let provider = match account.auth {
            Auth::OAuth(provider) => Some(provider),
            Auth::Password => None,
        };
        // Signing in happens in the browser; the app waits for it.
        let pending = match provider {
            Some(provider) => match oauth::begin(provider, Some(&account.email)) {
                Ok(pending) => {
                    cx.open_url(pending.url());
                    Some(pending)
                }
                Err(e) => return self.failed(oauth_problem(provider, &e.message), cx),
            },
            None => None,
        };
        cx.spawn(async move |this, cx| {
            let added = cx
                .background_spawn(async move {
                    if let Some(form) = proton {
                        return mail.add_proton_account(account, &form);
                    }
                    let secret = match pending {
                        Some(pending) => pending.finish(Duration::from_secs(300))?.refresh,
                        None => password.unwrap_or_default(),
                    };
                    let added = mail.add_account(account, &secret)?;
                    if let Some(smtp) = smtp_password.filter(|p| !p.is_empty()) {
                        mail.set_smtp_password(&added.id, &smtp)?;
                    }
                    Ok::<_, monomail_core::Error>(added)
                })
                .await;
            let _ = this.update(cx, |this, cx| match added {
                Ok(_) => {
                    this.adding = None;
                    this.accounts = this.mail.accounts();
                    cx.emit(SettingsEvent::Changed);
                    cx.notify();
                }
                Err(e) => {
                    use monomail_core::backend::proton::Wanted;
                    if let (Some(Wanted::HumanCheck(link)), Some(adding)) =
                        (Wanted::of(&e), this.adding.as_mut())
                    {
                        adding.proton.check = Some(link);
                    }
                    this.failed(e.message, cx)
                }
            });
        })
        .detach();
    }

    fn failed(&mut self, error: String, cx: &mut Context<Self>) {
        if let Some(adding) = self.adding.as_mut() {
            adding.busy = false;
            adding.error = Some(error);
        }
        cx.notify();
    }

    fn remove(&mut self, id: AccountId, cx: &mut Context<Self>) {
        if self.removing.as_ref() != Some(&id) {
            self.removing = Some(id);
            return cx.notify();
        }
        self.removing = None;
        if let Err(e) = self.mail.remove_account(&id) {
            eprintln!("monomail: {}", e.message);
        }
        self.accounts = self.mail.accounts();
        cx.emit(SettingsEvent::Changed);
        cx.notify();
    }

    fn edit_signature(&mut self, account: &Account, window: &mut Window, cx: &mut Context<Self>) {
        let text = account.signature.clone().unwrap_or_default();
        let editor = cx.new(|cx| {
            let mut field = TextField::new("Signature", "Your signature", cx)
                .with_rows(4)
                .with_font_size(theme::TEXT_BODY);
            let end = text.len();
            field.set_text(&text, end..end, cx);
            field
        });
        window.focus(&editor.focus_handle(cx), cx);
        self.signature = Some((account.id.clone(), editor));
        cx.notify();
    }

    fn save_signature(&mut self, cx: &mut Context<Self>) {
        let Some((id, editor)) = self.signature.take() else {
            return;
        };
        let text = editor.read(cx).text().trim_end().to_string();
        if let Some(mut account) = self.accounts.iter().find(|a| a.id == id).cloned() {
            account.signature = (!text.is_empty()).then_some(text);
            let _ = self.mail.update_account(account);
            self.accounts = self.mail.accounts();
        }
        cx.notify();
    }

    fn add_rule(&mut self, cx: &mut Context<Self>) {
        let value = self.rule_value.read(cx).text().trim().to_string();
        let target = self.rule_target.read(cx).text().trim().to_string();
        if value.is_empty() {
            return;
        }
        let then = match THENS[self.rule_then] {
            "Move to" if !target.is_empty() => Then::MoveTo { mailbox: target },
            "Label" if !target.is_empty() => Then::Label { label: target },
            "Mark as read" => Then::MarkRead,
            "Star" => Then::Star,
            "Trash" => Then::Trash,
            "Junk" => Then::Junk,
            "Archive" => Then::Archive,
            _ => return,
        };
        let mut rules = self.mail.rules();
        rules.push(Rule {
            name: format!("{} contains {value}", field_name(self.rule_field)),
            enabled: true,
            account: None,
            all: true,
            conditions: vec![Condition {
                field: self.rule_field,
                test: Test::Contains,
                value,
            }],
            then: vec![then],
        });
        let _ = self.mail.save_rules(&rules);
        self.rule_value.update(cx, |f, cx| f.clear(cx));
        self.rule_target.update(cx, |f, cx| f.clear(cx));
        cx.notify();
    }
}

const THENS: [&str; 7] = [
    "Archive",
    "Mark as read",
    "Star",
    "Move to",
    "Label",
    "Trash",
    "Junk",
];

fn field_name(field: Field) -> &'static str {
    match field {
        Field::From => "From",
        Field::To => "To or Cc",
        Field::Subject => "Subject",
        Field::Body => "Message",
        Field::List => "Mailing list",
    }
}

fn then_name(then: &Then) -> String {
    match then {
        Then::MarkRead => "mark as read".into(),
        Then::Star => "star".into(),
        Then::Archive => "archive".into(),
        Then::Trash => "move to Trash".into(),
        Then::Junk => "mark as junk".into(),
        Then::MoveTo { mailbox } => format!("move to {mailbox}"),
        Then::Label { label } => format!("label {label}"),
    }
}

fn oauth_problem(provider: OAuthProvider, error: &str) -> String {
    match provider {
        OAuthProvider::Google => {
            format!("{error} Or choose “Use an app password” to connect Gmail over IMAP.")
        }
        OAuthProvider::Microsoft => error.to_string(),
    }
}

/// `host:port` as a server: TLS on the ports that start with it.
fn server(text: &str, default_port: u16) -> Option<Server> {
    let text = text.trim();
    if text.is_empty() || text.contains(' ') {
        return None;
    }
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (text, default_port),
    };
    let security = match port {
        993 | 465 => Security::Tls,
        _ => Security::StartTls,
    };
    Some(Server::new(host, port, security))
}

/// A setting's row: what it is, a line saying more, and its control.
fn setting(
    title: &'static str,
    detail: &'static str,
    control: impl IntoElement,
) -> impl IntoElement {
    div()
        .py_2()
        .flex()
        .items_center()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text_size(px(theme::TEXT_BODY)).child(title))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(content(0.55))
                        .child(detail),
                ),
        )
        .child(control)
}

/// Choices side by side, the chosen one raised.
fn segments<T: Copy + PartialEq + 'static>(
    id: &'static str,
    choices: &[(T, &'static str)],
    chosen: T,
    pick: impl Fn(T, &mut App) + Clone + 'static,
) -> impl IntoElement {
    div()
        .p(px(2.))
        .rounded_full()
        .bg(content(0.08))
        .flex()
        .children(choices.iter().enumerate().map(|(index, (value, label))| {
            let (value, pick) = (*value, pick.clone());
            let on = value == chosen;
            div()
                .id((id, index))
                .h(px(22.))
                .px_3()
                .rounded_full()
                .flex()
                .items_center()
                .text_size(px(theme::TEXT_SMALL))
                .cursor_pointer()
                .when(on, |d| d.bg(theme::raised()).shadow(theme::raised_shadow()))
                .when(!on, |d| d.text_color(content(0.65)))
                .on_click(move |_, _, cx| pick(value, cx))
                .child(*label)
        }))
}

fn switch(id: &'static str, on: bool, flip: impl Fn(&mut App) + 'static) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .on_click(move |_, _, cx| flip(cx))
        .child(theme::switch(on, true))
}

fn labelled(label: &'static str, field: Entity<TextField>, focused: bool) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(content(0.6))
                .child(label),
        )
        .child(
            theme::field(if focused {
                theme::accent()
            } else {
                content(0.12)
            })
            .h(px(theme::FIELD_HEIGHT))
            .px_3()
            .child(div().flex_1().child(field)),
        )
}

impl Settings {
    fn accounts_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(adding) = &self.adding {
            let preset = adding.preset;
            let app_password = adding.app_password;
            let oauth =
                matches!(preset, Preset::Outlook) || (preset == Preset::Gmail && !app_password);
            let focused = |f: &Entity<TextField>, cx: &App| f.focus_handle(cx).is_focused(window);
            return div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_size(px(theme::TEXT_TITLE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Add an Account"),
                )
                .child(div().flex().flex_wrap().gap_2().children(
                    Preset::ALL.into_iter().enumerate().map(|(index, choice)| {
                        theme::text_button(
                            ("preset", index),
                            choice.name(),
                            if choice == preset {
                                ButtonLook::Primary
                            } else {
                                ButtonLook::Secondary
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(adding) = this.adding.as_mut() {
                                adding.preset = choice;
                                adding.error = None;
                            }
                            cx.notify();
                        }))
                    }),
                ))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(content(0.6))
                        .child(preset.hint()),
                )
                .child(labelled(
                    "Name",
                    adding.name.clone(),
                    focused(&adding.name, cx),
                ))
                .child(labelled(
                    "Email",
                    adding.email.clone(),
                    focused(&adding.email, cx),
                ))
                .when(!oauth, |d| {
                    d.child(labelled(
                        if preset == Preset::Proton {
                            "Bridge IMAP password"
                        } else if preset == Preset::ProtonApi {
                            "Proton password"
                        } else {
                            "Password"
                        },
                        adding.password.clone(),
                        focused(&adding.password, cx),
                    ))
                })
                .when(preset == Preset::Proton, |d| {
                    d.child(labelled(
                        "Incoming (IMAP) server",
                        adding.bridge_imap.clone(),
                        focused(&adding.bridge_imap, cx),
                    ))
                    .child(labelled(
                        "Outgoing (SMTP) server",
                        adding.bridge_smtp.clone(),
                        focused(&adding.bridge_smtp, cx),
                    ))
                    .child(labelled(
                        "Bridge SMTP password",
                        adding.bridge_smtp_password.clone(),
                        focused(&adding.bridge_smtp_password, cx),
                    ))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(content(0.6))
                            .child(
                                "Open Bridge, choose your account, and copy the passwords from \
                                 Mailbox details. Leave the SMTP password empty if it's the \
                                 same as IMAP's. Change the servers only if Bridge shows \
                                 different ports.",
                            ),
                    )
                })
                .when(preset == Preset::ProtonApi, |d| {
                    d.child(labelled(
                        "Mailbox password",
                        adding.proton.mailbox_password.clone(),
                        focused(&adding.proton.mailbox_password, cx),
                    ))
                    .child(labelled(
                        "2FA code",
                        adding.proton.totp.clone(),
                        focused(&adding.proton.totp, cx),
                    ))
                    .children(adding.proton.check.clone().map(|link| {
                        theme::text_button(
                            "proton-check",
                            "Open Proton's Human Check",
                            ButtonLook::Secondary,
                        )
                        .on_click(move |_, _, cx| cx.open_url(&link))
                    }))
                    .when(adding.proton.check.is_some(), |d| {
                        d.child(
                            div()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(content(0.6))
                                .child(
                                    "Finish the check in your browser, then add the account again.",
                                ),
                        )
                    })
                })
                .when(preset == Preset::Other, |d| {
                    d.child(labelled(
                        "Incoming (IMAP) server",
                        adding.imap.clone(),
                        focused(&adding.imap, cx),
                    ))
                    .child(labelled(
                        "Outgoing (SMTP) server",
                        adding.smtp.clone(),
                        focused(&adding.smtp, cx),
                    ))
                })
                .when(preset == Preset::Gmail, |d| {
                    d.child(
                        div()
                            .id("app-password")
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .text_size(px(theme::TEXT_SMALL))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(adding) = this.adding.as_mut() {
                                    adding.app_password = !adding.app_password;
                                }
                                cx.notify();
                            }))
                            .child(theme::checkbox(app_password))
                            .child("Use an app password over IMAP instead"),
                    )
                })
                .children(adding.error.clone().map(|e| {
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::danger())
                        .child(e)
                }))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .when(!self.accounts.is_empty(), |d| {
                            d.child(
                                theme::text_button("cancel-add", "Cancel", ButtonLook::Secondary)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adding = None;
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            theme::text_button(
                                "add-account",
                                if adding.busy {
                                    if oauth {
                                        "Waiting for the browser…"
                                    } else {
                                        "Connecting…"
                                    }
                                } else if oauth {
                                    "Sign In with Browser"
                                } else {
                                    "Add Account"
                                },
                                if adding.busy {
                                    ButtonLook::Disabled
                                } else {
                                    ButtonLook::Primary
                                },
                            )
                            .when(!adding.busy, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| this.add(cx)))
                            }),
                        ),
                )
                .into_any_element();
        }
        let removing = self.removing.clone();
        let accounts = self.accounts.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(accounts.into_iter().enumerate().map(|(index, account)| {
                let id = account.id.clone();
                let asked = removing.as_ref() == Some(&id);
                let editing = self.signature.as_ref().filter(|(a, _)| *a == id).map(|(_, f)| f.clone());
                let shown = account.clone();
                div()
                    .p_3()
                    .rounded(px(theme::RADIUS_CARD))
                    .border_1()
                    .border_color(content(0.08))
                    .bg(theme::card_fill())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(crate::reader::avatar(&account.address(), 32.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(theme::TEXT_BODY)).font_weight(FontWeight::MEDIUM).child(account.label.clone()))
                                    .child(
                                        div()
                                            .text_size(px(theme::TEXT_SMALL))
                                            .text_color(content(0.55))
                                            .child(format!("{} · {}", account.email, Mail::protocol_name(&account))),
                                    ),
                            )
                            .child(
                                theme::text_button(("signature", index), "Signature", ButtonLook::Ghost)
                                    .on_click(cx.listener(move |this, _, window, cx| this.edit_signature(&shown, window, cx))),
                            )
                            .child(
                                theme::text_button(("remove", index), if asked { "Remove from This Computer" } else { "Remove" }, if asked { ButtonLook::Destructive } else { ButtonLook::Caution })
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove(id.clone(), cx))),
                            ),
                    )
                    .when(asked, |d| {
                        d.child(
                            div()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(content(0.6))
                                .child("Its mail stays on the server; Monomail deletes its copy and signs out."),
                        )
                    })
                    .children(editing.map(|editor| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(div().p_2().rounded(px(theme::RADIUS_ROW)).border_1().border_color(theme::accent()).child(editor))
                            .child(
                                div().flex().justify_end().child(
                                    theme::text_button("save-signature", "Save Signature", ButtonLook::Primary)
                                        .on_click(cx.listener(|this, _, _, cx| this.save_signature(cx))),
                                ),
                            )
                    }))
            }))
            .child(
                div().pt_2().child(
                    theme::text_button("start-adding", "Add Account…", ButtonLook::Secondary)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_adding(cx);
                            this.focus(window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn general_page(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let settings = self.mail.settings();
        let prefs = cx.global::<Preferences>().clone();
        let mail = self.mail.clone();
        let change = move |cx: &mut App, f: &dyn Fn(&mut monomail_core::service::Settings)| {
            let mut settings = mail.settings();
            f(&mut settings);
            let _ = mail.set_settings(settings);
            cx.refresh_windows();
        };
        let (c1, c2, c3) = (change.clone(), change.clone(), change);
        div()
            .flex()
            .flex_col()
            .child(setting(
                "Undo Send",
                "How long a message waits before it goes.",
                segments(
                    "undo-send",
                    &[
                        (0u32, "Off"),
                        (5, "5 s"),
                        (10, "10 s"),
                        (20, "20 s"),
                        (30, "30 s"),
                    ],
                    settings.undo_send,
                    move |value, cx| c1(cx, &|s| s.undo_send = value),
                ),
            ))
            .child(setting(
                "Load remote content",
                "Pictures from the web can tell senders you read their mail.",
                switch("load-remote", settings.load_remote, move |cx| {
                    c2(cx, &|s| s.load_remote = !s.load_remote)
                }),
            ))
            .child(setting(
                "Group by conversation",
                "One row for each conversation, rather than each message.",
                switch("threaded", settings.threaded, move |cx| {
                    c3(cx, &|s| s.threaded = !s.threaded)
                }),
            ))
            .child(setting(
                "Mark as read when opened",
                "Opening a conversation marks it read.",
                switch("mark-read", prefs.mark_read_on_open, |cx| {
                    preferences::update(cx, |p| p.mark_read_on_open = !p.mark_read_on_open)
                }),
            ))
            .into_any_element()
    }

    fn rules_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let rules = self.mail.rules();
        let needs_target = matches!(THENS[self.rule_then], "Move to" | "Label");
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(content(0.6))
                    .child("Rules act on new mail as it arrives, on every device's copy."),
            )
            .children(rules.iter().cloned().enumerate().map(|(index, rule)| {
                let what: Vec<String> = rule.then.iter().map(then_name).collect();
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(theme::RADIUS_ROW))
                    .bg(content(0.05))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id(("rule-on", index))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut rules = this.mail.rules();
                                if let Some(rule) = rules.get_mut(index) {
                                    rule.enabled = !rule.enabled;
                                }
                                let _ = this.mail.save_rules(&rules);
                                cx.notify();
                            }))
                            .child(theme::switch(rule.enabled, true)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(theme::TEXT_BODY))
                            .child(format!("If {}, then {}", rule.name, what.join(" and "))),
                    )
                    .child(
                        theme::row_icon_button(
                            ("rule-delete", index),
                            "Delete Rule",
                            "trash",
                            content(0.55),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut rules = this.mail.rules();
                            if index < rules.len() {
                                rules.remove(index);
                            }
                            let _ = this.mail.save_rules(&rules);
                            cx.notify();
                        })),
                    )
            }))
            .child(
                div()
                    .pt_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(theme::TEXT_BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child("New rule"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(theme::TEXT_SMALL))
                            .child("If")
                            .child(
                                theme::text_button(
                                    "rule-field",
                                    field_name(self.rule_field),
                                    ButtonLook::Secondary,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.rule_field = match this.rule_field {
                                            Field::From => Field::To,
                                            Field::To => Field::Subject,
                                            Field::Subject => Field::Body,
                                            Field::Body => Field::List,
                                            Field::List => Field::From,
                                        };
                                        cx.notify();
                                    },
                                )),
                            )
                            .child("contains")
                            .child(div().flex_1().child(labelled_bare(
                                self.rule_value.clone(),
                                self.rule_value.focus_handle(cx).is_focused(window),
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(theme::TEXT_SMALL))
                            .child("then")
                            .child(
                                theme::text_button(
                                    "rule-then",
                                    THENS[self.rule_then],
                                    ButtonLook::Secondary,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.rule_then = (this.rule_then + 1) % THENS.len();
                                        cx.notify();
                                    },
                                )),
                            )
                            .when(needs_target, |d| {
                                d.child(div().flex_1().child(labelled_bare(
                                    self.rule_target.clone(),
                                    self.rule_target.focus_handle(cx).is_focused(window),
                                )))
                            })
                            .when(!needs_target, |d| d.child(div().flex_1()))
                            .child(
                                theme::text_button("add-rule", "Add Rule", ButtonLook::Primary)
                                    .on_click(cx.listener(|this, _, _, cx| this.add_rule(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn agents_page(&self) -> gpui::AnyElement {
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "monomail".into());
        let config = format!(
            "{{\n  \"mcpServers\": {{\n    \"monomail\": {{\n      \"command\": \"{exe}\",\n      \"args\": [\"mcp\"]\n    }}\n  }}\n}}"
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_size(px(theme::TEXT_BODY)).child(
                "Agents can read, search, sort and write your mail through Monomail's MCP server, \
                 with the same Undo Send and undo history as this window.",
            ))
            .child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(content(0.6))
                    .child("Add this to your agent's MCP settings:"),
            )
            .child(
                div()
                    .p_3()
                    .rounded(px(theme::RADIUS_ROW))
                    .bg(theme::well())
                    .font_family(theme::MONO_FONT)
                    .text_size(px(theme::TEXT_SMALL))
                    .child(config.clone()),
            )
            .child(div().child(
                theme::text_button("copy-config", "Copy", ButtonLook::Secondary).on_click(
                    move |_, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(config.clone()))
                    },
                ),
            ))
            .into_any_element()
    }
}

fn labelled_bare(field: Entity<TextField>, focused: bool) -> impl IntoElement {
    theme::field(if focused {
        theme::accent()
    } else {
        content(0.12)
    })
    .h(px(theme::FIELD_HEIGHT))
    .px_3()
    .child(div().flex_1().child(field))
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        theme::floating(theme::Elevation::Popover)
            .px_2()
            .py_1()
            .text_size(px(theme::TEXT_SMALL))
            .child(div().relative().child(self.0.clone()))
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = [
            (Page::Accounts, "Accounts", "user"),
            (Page::General, "General", "sliders"),
            (Page::Appearance, "Appearance", "palette"),
            (Page::Rules, "Rules", "filter"),
            (Page::Agents, "Agents", "bot"),
        ];
        let body = match self.page {
            Page::Accounts => self.accounts_page(window, cx),
            Page::General => self.general_page(cx),
            Page::Appearance => self.appearance_page(window, cx),
            Page::Rules => self.rules_page(window, cx),
            Page::Agents => self.agents_page(),
        };
        let can_close = !self.accounts.is_empty() || self.adding.is_none();
        div()
            .id("settings")
            .key_context("Sheet")
            .track_focus(&self.focus)
            .absolute()
            .inset_0()
            .bg(theme::scrim(1.))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if let Some(kind) = this.dragging {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.slide(kind, event.position.x, cx);
                    } else {
                        this.dragging = None;
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = None),
            )
            .on_action(cx.listener(|this, _: &Cancel, _, cx| this.close(cx)))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if this.adding.is_some() {
                    this.add(cx);
                } else if this.signature.is_some() {
                    this.save_signature(cx);
                }
            }))
            .child(crate::motion::rise_in(
                theme::floating(theme::Elevation::Sheet)
                    .w(px(720.))
                    .h(px(560.))
                    .flex()
                    .overflow_hidden()
                    .child(
                        div()
                            .relative()
                            .w(px(180.))
                            .h_full()
                            .flex_shrink_0()
                            .p(px(theme::CARD_PADDING))
                            .border_r_1()
                            .border_color(content(0.08))
                            .flex()
                            .flex_col()
                            .child(theme::section_label("Settings"))
                            .children(pages.into_iter().map(|(page, name, icon)| {
                                let on = self.page == page;
                                theme::row_slot(name)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.page = page;
                                        cx.notify();
                                    }))
                                    .child(
                                        theme::row(on)
                                            .child(
                                                theme::icon(icon, 14.)
                                                    .text_color(theme::row_muted(on)),
                                            )
                                            .child(name),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id("settings-page")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .p_5()
                                    .child(body),
                            )
                            .child(
                                div()
                                    .h(px(48.))
                                    .flex_shrink_0()
                                    .px_5()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .border_t_1()
                                    .border_color(content(0.08))
                                    .when(can_close, |d| {
                                        d.child(
                                            theme::text_button("done", "Done", ButtonLook::Primary)
                                                .on_click(
                                                    cx.listener(|this, _, _, cx| this.close(cx)),
                                                ),
                                        )
                                    }),
                            ),
                    ),
                "settings-in",
            ))
    }
}
