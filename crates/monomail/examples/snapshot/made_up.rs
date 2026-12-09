//! A made-up mailbox, so the pictures show nobody's mail.

use monomail_core::Result;
use monomail_core::accounts::{Account, Accounts, Auth, OAuthProvider, Protocol, Security, Server};
use monomail_core::model::{AccountId, Flags, Role};
use monomail_core::store::{Incoming, RemoteMailbox, Store};
use std::path::Path;

pub const ME: &str = "personal";
pub const WORK: &str = "work";

/// Fills `dir` with two accounts and their mail, as the app keeps them.
pub fn fill(dir: &Path) -> Result<Store> {
    let accounts = Accounts::at(dir.join("accounts.json"));
    accounts.save(Account {
        id: AccountId(ME.into()),
        label: "Personal".into(),
        name: "Robin Vale".into(),
        email: "robin@example.com".into(),
        aliases: vec![],
        protocol: Protocol::Imap {
            imap: Server::new("imap.example.com", 993, Security::Tls),
            smtp: Server::new("smtp.example.com", 465, Security::Tls),
            login: None,
        },
        auth: Auth::Password,
        color: Some("#4f8cff".into()),
        signature: Some("Robin".into()),
        keep_days: None,
    })?;
    accounts.save(Account {
        id: AccountId(WORK.into()),
        label: "Work".into(),
        name: "Robin Vale".into(),
        email: "robin@studio.example".into(),
        aliases: vec![],
        protocol: Protocol::Gmail,
        auth: Auth::OAuth(OAuthProvider::Google),
        color: Some("#e0745a".into()),
        signature: None,
        keep_days: None,
    })?;

    let store = Store::open(&dir.join("mail.sqlite"))?;
    let me = AccountId(ME.into());
    let work = AccountId(WORK.into());
    let boxes = |list: &[(&str, Role, bool)]| -> Vec<RemoteMailbox> {
        list.iter()
            .map(|(path, role, label)| RemoteMailbox {
                remote: (*path).into(),
                name: path.rsplit('/').next().unwrap_or(path).into(),
                path: (*path).into(),
                role: *role,
                is_label: *label,
                color: None,
            })
            .collect()
    };
    let mine = store.set_mailboxes(
        &me,
        &boxes(&[
            ("INBOX", Role::Inbox, false),
            ("Drafts", Role::Drafts, false),
            ("Sent", Role::Sent, false),
            ("Archive", Role::Archive, false),
            ("Junk", Role::Junk, false),
            ("Trash", Role::Trash, false),
            ("Receipts", Role::Custom, false),
            ("Travel", Role::Custom, false),
            ("Travel/Japan", Role::Custom, false),
        ]),
    )?;
    let theirs = store.set_mailboxes(
        &work,
        &boxes(&[
            ("INBOX", Role::Inbox, true),
            ("[Gmail]/Sent Mail", Role::Sent, true),
            ("[Gmail]/All Mail", Role::All, true),
            ("[Gmail]/Spam", Role::Junk, true),
            ("[Gmail]/Trash", Role::Trash, true),
            ("Clients", Role::Custom, true),
            ("Hiring", Role::Custom, true),
        ]),
    )?;
    let at = |list: &[monomail_core::model::Mailbox], name: &str| {
        list.iter()
            .find(|m| m.name == name)
            .map(|m| m.id)
            .expect("made-up mailbox")
    };
    let inbox = at(&mine, "INBOX");
    let sent = at(&mine, "Sent");
    let receipts = at(&mine, "Receipts");
    let travel = at(&mine, "Japan");
    let work_inbox = at(&theirs, "INBOX");
    let clients = at(&theirs, "Clients");

    let mut serial = 0;
    let mut put = |account: &AccountId,
                   boxes: Vec<monomail_core::model::MailboxId>,
                   raw: String,
                   flags: Flags|
     -> Result<()> {
        serial += 1;
        store.upsert(
            account,
            &Incoming {
                remote: serial.to_string(),
                size: raw.len(),
                raw: raw.into_bytes(),
                complete: true,
                flags,
                mailboxes: boxes.into_iter().map(|b| (b, Some(serial))).collect(),
                ..Incoming::default()
            },
        )?;
        Ok(())
    };
    let read = Flags {
        seen: true,
        ..Flags::default()
    };
    let unread = Flags::default();
    let starred = Flags {
        seen: true,
        flagged: true,
        ..Flags::default()
    };

    put(
        &me,
        vec![inbox],
        plain(
            "m1@ex",
            "Maya Okafor <maya@example.org>",
            "robin@example.com",
            "Dinner on Friday?",
            "Wed, 9 Dec 2026 09:41:00 +0000",
            None,
            "Hey Robin,\n\nAre you still up for dinner on Friday? There's a new place on Harbour Street that does a tasting menu. I can book for 7:30 if that works.\n\nMaya",
        ),
        unread,
    )?;
    put(
        &me,
        vec![sent],
        plain(
            "m2@ex",
            "Robin Vale <robin@example.com>",
            "maya@example.org",
            "Re: Dinner on Friday?",
            "Wed, 9 Dec 2026 10:02:00 +0000",
            Some("m1@ex"),
            "Yes! 7:30 is perfect. I'll bring the wine.\n\nRobin",
        ),
        read,
    )?;
    put(
        &me,
        vec![inbox],
        plain(
            "m3@ex",
            "Maya Okafor <maya@example.org>",
            "robin@example.com",
            "Re: Dinner on Friday?",
            "Wed, 9 Dec 2026 10:15:00 +0000",
            Some("m2@ex"),
            "Booked. See you there. They said the table is by the window, so bring a jacket in case it's cold.\n\nhttps://harbour.example/menu",
        ),
        unread,
    )?;
    put(
        &me,
        vec![inbox],
        html(
            "m4@ex",
            "Northwind Air <trips@northwind.example>",
            "robin@example.com",
            "Your trip to Kyoto is confirmed",
            "Tue, 8 Dec 2026 18:20:00 +0000",
            "<html><body><p><img src=\"https://northwind.example/logo.png\" width=140 alt=\"Northwind\"></p><h1>Your trip is confirmed</h1><p>Booking reference <b>NW8K2Q</b></p>\
         <table><tr><td>Depart</td><td>Fri 15 Jan, 11:05</td></tr><tr><td>Arrive</td><td>Sat 16 Jan, 15:40</td></tr></table>\
         <p><img src=\"https://track.northwind.example/open.gif\" width=1 height=1></p>\
         <p><a href=\"https://northwind.example/manage\">Manage your booking</a></p></body></html>",
        ),
        unread,
    )?;
    put(
        &me,
        vec![inbox, travel],
        with_attachment(
            "m5@ex",
            "Kenji Sato <kenji@example.jp>",
            "robin@example.com",
            "Itinerary for January",
            "Tue, 8 Dec 2026 07:12:00 +0000",
            "Hi Robin,\n\nI've attached the itinerary we talked about. The ryokan in Arashiyama has a room for the 17th and 18th. Let me know and I'll confirm.\n\nKenji",
            "itinerary.pdf",
        ),
        starred,
    )?;
    put(
        &me,
        vec![inbox, receipts],
        plain(
            "m6@ex",
            "Corner Books <orders@cornerbooks.example>",
            "robin@example.com",
            "Your order has shipped",
            "Mon, 7 Dec 2026 15:03:00 +0000",
            None,
            "Good news: order #20417 is on its way.\n\n1 × The Overstory\n1 × A Field Guide to Getting Lost\n\nTotal: $38.50",
        ),
        read,
    )?;
    put(
        &me,
        vec![inbox],
        list(
            "m7@ex",
            "The Weekly Loop <hello@loop.example>",
            "robin@example.com",
            "Issue 112: Small tools, long lives",
            "Sun, 6 Dec 2026 08:00:00 +0000",
            "This week: why the tools we keep for decades are small, plain and repairable. Plus five links worth your time.",
        ),
        read,
    )?;
    put(
        &me,
        vec![inbox],
        plain(
            "m8@ex",
            "Dad <dad@example.net>",
            "robin@example.com",
            "Photos from the weekend",
            "Sat, 5 Dec 2026 20:44:00 +0000",
            None,
            "The garden finally looks like something. Mum says hello. Call us on Sunday?",
        ),
        read,
    )?;
    put(
        &me,
        vec![inbox],
        invite(
            "m9@ex",
            "Priya Nair <priya@example.org>",
            "robin@example.com",
            "Invitation: Book club, Thu 17 Dec 19:00",
            "Fri, 4 Dec 2026 12:00:00 +0000",
        ),
        read,
    )?;
    put(
        &me,
        vec![inbox],
        plain(
            "m10@ex",
            "City Library <notices@library.example>",
            "robin@example.com",
            "Two items due soon",
            "Thu, 3 Dec 2026 09:00:00 +0000",
            None,
            "Two items on your card are due back on 10 December. You can renew them online.",
        ),
        read,
    )?;

    put(
        &work,
        vec![work_inbox, clients],
        plain(
            "w1@ex",
            "Alex Moreau <alex@client.example>",
            "robin@studio.example",
            "Feedback on the second round",
            "Wed, 9 Dec 2026 08:30:00 +0000",
            None,
            "Robin, the team loved the new direction. Two small notes: the header feels heavy on mobile, and can we try the warmer accent? Otherwise we're ready to go.",
        ),
        unread,
    )?;
    put(
        &work,
        vec![work_inbox],
        plain(
            "w2@ex",
            "Sam Lee <sam@studio.example>",
            "robin@studio.example",
            "Standup notes",
            "Wed, 9 Dec 2026 07:55:00 +0000",
            None,
            "Shipped: onboarding copy, icon set. Blocked: waiting on fonts licence. Today: invoices.",
        ),
        read,
    )?;
    put(
        &work,
        vec![work_inbox],
        plain(
            "w3@ex",
            "Billing <billing@hosting.example>",
            "robin@studio.example",
            "Invoice INV-3381 is available",
            "Mon, 7 Dec 2026 11:00:00 +0000",
            None,
            "Your invoice for November is ready. Amount due: $24.00.",
        ),
        read,
    )?;
    Ok(store)
}

fn headers(
    id: &str,
    from: &str,
    to: &str,
    subject: &str,
    date: &str,
    parent: Option<&str>,
) -> String {
    let mut out = format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: {date}\r\nMessage-ID: <{id}>\r\nMIME-Version: 1.0\r\n"
    );
    if let Some(parent) = parent {
        out.push_str(&format!(
            "In-Reply-To: <{parent}>\r\nReferences: <{parent}>\r\n"
        ));
    }
    out
}

fn plain(
    id: &str,
    from: &str,
    to: &str,
    subject: &str,
    date: &str,
    parent: Option<&str>,
    body: &str,
) -> String {
    format!(
        "{}Content-Type: text/plain; charset=utf-8\r\n\r\n{}\r\n",
        headers(id, from, to, subject, date, parent),
        body.replace('\n', "\r\n")
    )
}

fn html(id: &str, from: &str, to: &str, subject: &str, date: &str, body: &str) -> String {
    format!(
        "{}Content-Type: text/html; charset=utf-8\r\n\r\n{body}\r\n",
        headers(id, from, to, subject, date, None)
    )
}

fn list(id: &str, from: &str, to: &str, subject: &str, date: &str, body: &str) -> String {
    format!(
        "{}List-Id: <weekly.loop.example>\r\nList-Unsubscribe: <mailto:leave@loop.example>, <https://loop.example/leave>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n",
        headers(id, from, to, subject, date, None)
    )
}

fn with_attachment(
    id: &str,
    from: &str,
    to: &str,
    subject: &str,
    date: &str,
    body: &str,
    file: &str,
) -> String {
    format!(
        "{}Content-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}\r\n--b1\r\nContent-Type: application/pdf; name=\"{file}\"\r\nContent-Disposition: attachment; filename=\"{file}\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQKJcfsj6IKMSAwIG9iago8PC9UeXBlL0NhdGFsb2c+PgplbmRvYmoKdHJhaWxlcgo8PC9Sb290IDEgMCBSPj4KJSVFT0YK\r\n--b1--\r\n",
        headers(id, from, to, subject, date, None),
        body.replace('\n', "\r\n")
    )
}

fn invite(id: &str, from: &str, to: &str, subject: &str, date: &str) -> String {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nPRODID:-//made up//EN\r\nBEGIN:VEVENT\r\nUID:book-club-17@example.org\r\nDTSTART:20261217T190000Z\r\nDTEND:20261217T210000Z\r\nSUMMARY:Book club\r\nLOCATION:Priya's place\r\nORGANIZER;CN=Priya Nair:mailto:priya@example.org\r\nATTENDEE;CN=Robin Vale;PARTSTAT=NEEDS-ACTION:mailto:robin@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    format!(
        "{}Content-Type: multipart/alternative; boundary=\"b2\"\r\n\r\n--b2\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nWe're reading The Overstory. Bring snacks!\r\n--b2\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n{ics}--b2--\r\n",
        headers(id, from, to, subject, date, None)
    )
}
