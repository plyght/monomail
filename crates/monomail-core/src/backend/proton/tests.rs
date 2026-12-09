//! The Proton backend against a made-up Proton on this computer: it plays
//! SRP with `proton-srp`'s server side and serves keys and mail encrypted
//! with Proton's own crates. Nothing here talks to Proton.

use super::*;
use crate::store::FlagChange;
use proton_crypto_account::keys::{
    AddressKeys, ArmoredPrivateKey, KeyFlag, KeyId, LocalAddressKey, UnlockedUserKeys, UserKeys,
};
use proton_crypto_account::proton_crypto::ProtonSRP;
use proton_crypto_account::proton_crypto::crypto::{
    DataEncoding, Decryptor, DecryptorSync, Encryptor, EncryptorSync, KeyGenerator,
    KeyGeneratorAlgorithm, KeyGeneratorSync, PGPMessage, SessionKeyAlgorithm, VerifiedData,
};
use proton_crypto_account::salts::{KeySalt, Salts};
use proton_srp::{
    RPGPVerifier, SRPAuth, SRPVerifierB64, ServerClientProof, ServerClientVerifier,
    ServerInteraction,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

// A user key locked with the password "password" and its salt, from
// proton-crypto-account's example (MIT, Proton AG).
const LOCKED_USER_KEY: &str = "-----BEGIN PGP PRIVATE KEY BLOCK-----

xYYEZie3jRYJKwYBBAHaRw8BAQdAAp+4PE1Sf5V95XrIY/P2dUNk1TOojoEG
LuuOzULTa1v+CQMINYn0u3DCV01gjT+Noe2HzLxwP2hieZC1aoGCxSrLn0fs
LeShqv2pCPZ+SdrjXB5s5Rq7OP5Kr/2gN+0KS0yLGdyirFZWe6m5T8j20UQ5
0M07bm90X2Zvcl9lbWFpbF91c2VAZG9tYWluLnRsZCA8bm90X2Zvcl9lbWFp
bF91c2VAZG9tYWluLnRsZD7CjAQQFgoAPgWCZie3jQQLCQcICZA4nKgbRZBl
GQMVCAoEFgACAQIZAQKbAwIeARYhBOZJEArPLqrMMxX8fzicqBtFkGUZAADk
/AD+LA6NW1K+Z3IT66/DEtjH0cmw6HNqxkBdT7kaL2o5pAMA/j9b4JCurWk/
62MBM4I9RwXzSo8lmgPiYwPp4d/xgEsMx4sEZie3jRIKKwYBBAGXVQEFAQEH
QHvLC7RWIDsorX5ZmYwjZbUhbXnEcO2sYt8OFaIh5KtHAwEIB/4JAwhKivkG
shycUGA6wZtPR2HqO6+jvvSlRau/g2eZnWqhnvB4iIYTcD+CPpcPnWrrNgTz
AU+kQ5sVrP6OiKKHIkUvHT5+MwelTbcpievGx2zGwngEGBYKACoFgmYnt40J
kDicqBtFkGUZApsMFiEE5kkQCs8uqswzFfx/OJyoG0WQZRkAAJ6BAQDv4nBl
Nnj0W7XiAjiwRmVrY/sdybelB6j01p7UrcVAxQEAtEmT2cSIScVdWH1j3H9l
0gGE7amH+cm6CjXOA7+Uwwc=
=RGJ0
-----END PGP PRIVATE KEY BLOCK-----
";
const USER_KEY_ID: &str =
    "aTdvCsWuv2V_YQQ5nLKsWPkHWMrlHfUxL9aTWakz6blhwI0q_j4MKnxO29xMQ4slCRvo3lFLE8ljb3kvMP2PQQ==";
const USER_KEY_SALT: &str = "6bIzN4A8bOwmsiEuCPj74g==";
const PASSWORD: &str = "password";

// An SRP modulus signed by Proton, from proton-srp's example (MIT, Proton AG).
const MODULUS: &str = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\nW2z5HBi8RvsfYzZTS7qBaUxxPhsfHJFZpu3Kd6s1JafNrCCH9rfvPLrfuqocxWPgWDH2R8neK7PkNvjxto9TStuY5z7jAzWRvFWN9cQhAKkdWgy0JY6ywVn22+HFpF4cYesHrqFIKUPDMSSIlWjBVmEJZ/MusD44ZT29xcPrOqeZvwtCffKtGAIjLYPZIEbZKnDM1Dm3q2K/xS5h+xdhjnndhsrkwm9U9oyA2wxzSXFL+pdfj2fOdRwuR5nW0J2NFrq3kJjkRmpO/Genq1UW+TEknIWAb6VzJJJA244K/H8cnSx2+nSNZO3bbo6Ys228ruV9A8m6DhxmS+bihN3ttQ==\n-----BEGIN PGP SIGNATURE-----\nVersion: ProtonMail\nComment: https://protonmail.com\n\nwl4EARYIABAFAlwB1j0JEDUFhcTpUY8mAAD8CgEAnsFnF4cF0uSHKkXa1GIa\nGO86yMV4zDZEZcDSJo0fgr8A/AlupGN9EdHlsrZLmTA1vhIx+rOgxdEff28N\nkvNM7qIK\n=q6vu\n-----END PGP SIGNATURE-----";

// A request the made-up server saw.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

type Handler = Arc<dyn Fn(&Seen) -> (u16, Vec<u8>) + Send + Sync>;

/// Serves `handler` on a free local port; returns its root.
fn serve(handler: Handler) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let handler = handler.clone();
            std::thread::spawn(move || answer(stream, &*handler));
        }
    });
    base
}

fn answer(mut stream: TcpStream, handler: &(dyn Fn(&Seen) -> (u16, Vec<u8>) + Send + Sync)) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let (status, reply) = handler(&Seen {
        method,
        path,
        headers,
        body,
    });
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.len()
    );
    let _ = stream.write_all(&reply);
}

/// Keys made up for the test.
struct Keys<P: PGPProviderSync> {
    user: LockedKey,
    address: LockedKey,
    address_private: P::PrivateKey,
    address_public: P::PublicKey,
    friend_private: P::PrivateKey,
    friend_public: String,
}

fn make_keys<P: PGPProviderSync>(pgp: &P) -> Keys<P> {
    let user = LockedKey {
        id: KeyId::from(USER_KEY_ID),
        version: 3,
        private_key: ArmoredPrivateKey::from(LOCKED_USER_KEY),
        token: None,
        signature: None,
        activation: None,
        primary: true,
        active: true,
        flags: None,
        recovery_secret: None,
        recovery_secret_signature: None,
        address_forwarding_id: None,
    };
    let secret = Salts::new(vec![Salt {
        id: user.id.clone(),
        key_salt: Some(KeySalt::from(USER_KEY_SALT.to_owned())),
    }])
    .salt_for_key(&ProtonSRP::new_sync(), &user.id, PASSWORD.as_bytes())
    .unwrap();
    let unlocked: UnlockedUserKeys<P> = UserKeys::new(vec![user.clone()])
        .unlock(pgp, &secret)
        .unlocked_keys
        .into();
    let local = LocalAddressKey::generate(
        pgp,
        "me@proton.me",
        KeyGeneratorAlgorithm::default(),
        KeyFlag::default(),
        true,
        unlocked.primary().unwrap(),
    )
    .unwrap();
    let address = LockedKey {
        id: KeyId::from("address-key"),
        version: 3,
        private_key: local.private_key,
        token: local.token,
        signature: local.signature,
        activation: None,
        primary: true,
        active: true,
        flags: Some(KeyFlag::default()),
        recovery_secret: None,
        recovery_secret_signature: None,
        address_forwarding_id: None,
    };
    let opened = AddressKeys::new(vec![address.clone()])
        .unlock(pgp, unlocked.as_slice(), None)
        .unlocked_keys
        .remove(0);
    let friend_private = pgp
        .new_key_generator()
        .with_user_id("Friend", "friend@proton.me")
        .generate()
        .unwrap();
    let friend_public = pgp.private_key_to_public_key(&friend_private).unwrap();
    let friend_public = String::from_utf8(
        pgp.public_key_export(&friend_public, DataEncoding::Armor)
            .unwrap()
            .as_ref()
            .to_vec(),
    )
    .unwrap();
    Keys {
        user,
        address,
        address_private: opened.private_key,
        address_public: opened.public_key,
        friend_private,
        friend_public,
    }
}

/// What the made-up Proton knows and has seen.
struct State {
    log: Vec<Seen>,
    verifier: SRPVerifierB64,
    srp: Option<ServerInteraction>,
    two_factor: u32,
    password_mode: u32,
    human_check: bool,
    access: String,
    refresh: String,
    rotations: u32,
    user_key: Value,
    address_key: Value,
    friend_key: String,
    messages: Vec<Value>,
    attachments: HashMap<String, Vec<u8>>,
    latest: String,
    events: HashMap<String, Value>,
}

struct Fake<P: PGPProviderSync> {
    base: String,
    state: Arc<Mutex<State>>,
    keys: Keys<P>,
    pgp: P,
}

fn ok(mut value: Value) -> (u16, Vec<u8>) {
    value["Code"] = json!(1000);
    (200, serde_json::to_vec(&value).unwrap())
}

fn refuse(status: u16, value: Value) -> (u16, Vec<u8>) {
    (status, serde_json::to_vec(&value).unwrap())
}

fn handle(state: &Mutex<State>, seen: &Seen) -> (u16, Vec<u8>) {
    let mut s = state.lock().unwrap();
    s.log.push(seen.clone());
    let body = seen.json();
    let path = seen.path.split('?').next().unwrap_or("").to_string();
    let as_get = seen.header("x-http-method-override") == Some("GET");
    match (seen.method.as_str(), path.as_str()) {
        ("POST", "/auth/v4/info") => {
            let verifier = ServerClientVerifier::try_from(&s.verifier).unwrap();
            let mut server = ServerInteraction::new_with_modulus_extractor(
                &RPGPVerifier::default(),
                MODULUS,
                &verifier,
            )
            .unwrap();
            let challenge = server.generate_challenge();
            s.srp = Some(server);
            ok(json!({
                "Version": 4,
                "Modulus": MODULUS,
                "ServerEphemeral": challenge.encode_b64(),
                "Salt": s.verifier.salt,
                "SRPSession": "srp-session",
            }))
        }
        ("POST", "/auth/v4") => {
            if s.human_check && seen.header("x-pm-human-verification-token") != Some("hv-token") {
                return refuse(
                    422,
                    json!({
                        "Code": 9001,
                        "Error": "Human verification required",
                        "Details": {
                            "HumanVerificationMethods": ["captcha"],
                            "HumanVerificationToken": "hv-token",
                        },
                    }),
                );
            }
            let proof = ServerClientProof::new(
                body["ClientEphemeral"].as_str().unwrap_or(""),
                body["ClientProof"].as_str().unwrap_or(""),
            )
            .unwrap();
            let verified = s.srp.as_mut().unwrap().verify_proof(&proof);
            match verified {
                Ok(server_proof) => {
                    s.rotations += 1;
                    s.access = format!("access-{}", s.rotations);
                    s.refresh = format!("refresh-{}", s.rotations);
                    ok(json!({
                        "UID": "uid-1",
                        "AccessToken": s.access,
                        "RefreshToken": s.refresh,
                        "ServerProof": server_proof.encode_b64(),
                        "2FA": { "Enabled": s.two_factor },
                        "PasswordMode": s.password_mode,
                    }))
                }
                Err(_) => refuse(
                    422,
                    json!({ "Code": 8002, "Error": "Incorrect login credentials" }),
                ),
            }
        }
        ("POST", "/auth/v4/refresh") => {
            if body["RefreshToken"] != json!(s.refresh) || seen.header("x-pm-uid") != Some("uid-1")
            {
                return refuse(
                    422,
                    json!({ "Code": 10013, "Error": "Invalid refresh token" }),
                );
            }
            s.rotations += 1;
            s.access = format!("access-{}", s.rotations);
            s.refresh = format!("refresh-{}", s.rotations);
            ok(json!({ "UID": "uid-1", "AccessToken": s.access, "RefreshToken": s.refresh }))
        }
        _ if seen.header("authorization") != Some(&format!("Bearer {}", s.access)) => {
            refuse(401, json!({ "Code": 401, "Error": "Invalid access token" }))
        }
        ("POST", "/auth/v4/2fa") => {
            if body["TwoFactorCode"] == json!("123456") {
                ok(json!({ "Scopes": ["mail"] }))
            } else {
                refuse(422, json!({ "Code": 8002, "Error": "Incorrect code" }))
            }
        }
        ("DELETE", "/auth/v4") => ok(json!({})),
        ("GET", "/core/v4/users") => ok(json!({ "User": { "Keys": [s.user_key] } })),
        ("GET", "/core/v4/addresses") => ok(json!({ "Addresses": [{
            "ID": "addr-1",
            "Email": "me@proton.me",
            "DisplayName": "Me",
            "Send": 1,
            "Status": 1,
            "Order": 1,
            "Keys": [s.address_key],
        }] })),
        ("GET", "/core/v4/keys/salts") => ok(json!({ "KeySalts": [
            { "ID": USER_KEY_ID, "KeySalt": USER_KEY_SALT },
        ] })),
        ("GET", "/core/v4/labels") if seen.path.ends_with("Type=3") => ok(json!({ "Labels": [
            { "ID": "folder-1", "Name": "Receipts", "Path": "Receipts", "Color": "#ff0000", "Type": 3 },
        ] })),
        ("GET", "/core/v4/labels") => ok(json!({ "Labels": [
            { "ID": "label-1", "Name": "Work", "Path": "Work", "Color": "#00ff00", "Type": 1 },
        ] })),
        ("GET", "/core/v4/events/latest") => ok(json!({ "EventID": s.latest })),
        ("GET", p) if p.starts_with("/core/v4/events/") => {
            let id = &p["/core/v4/events/".len()..];
            ok(s.events
                .get(id)
                .cloned()
                .unwrap_or_else(|| json!({ "EventID": id, "More": 0 })))
        }
        ("GET", "/core/v4/keys") => {
            if seen.path.contains("friend%40proton.me") {
                ok(
                    json!({ "RecipientType": 1, "Keys": [{ "Flags": 3, "PublicKey": s.friend_key }] }),
                )
            } else {
                refuse(
                    422,
                    json!({ "Code": 33102, "Error": "Email address not found" }),
                )
            }
        }
        ("POST", "/mail/v4/messages") if as_get => {
            let wanted: Option<Vec<String>> = body["ID"].as_array().map(|ids| {
                ids.iter()
                    .filter_map(|i| i.as_str().map(String::from))
                    .collect()
            });
            let page = body["Page"].as_u64().unwrap_or(0);
            let messages: Vec<Value> = s
                .messages
                .iter()
                .filter(|m| {
                    page == 0
                        && wanted
                            .as_ref()
                            .is_none_or(|ids| ids.iter().any(|i| m["ID"] == json!(i)))
                })
                .cloned()
                .collect();
            ok(json!({ "Total": messages.len(), "Messages": messages }))
        }
        ("POST", "/mail/v4/messages") => ok(json!({ "Message": { "ID": "draft-1" } })),
        ("POST", "/mail/v4/messages/draft-1") => ok(json!({ "Sent": { "ID": "draft-1" } })),
        ("POST", "/mail/v4/attachments") => ok(json!({ "Attachment": { "ID": "upload-1" } })),
        ("GET", p) if p.starts_with("/mail/v4/messages/") => {
            let id = &p["/mail/v4/messages/".len()..];
            match s.messages.iter().find(|m| m["ID"] == json!(id)) {
                Some(m) => ok(json!({ "Message": m })),
                None => refuse(
                    422,
                    json!({ "Code": 15052, "Error": "Message does not exist" }),
                ),
            }
        }
        ("GET", p) if p.starts_with("/mail/v4/attachments/") => {
            let id = &p["/mail/v4/attachments/".len()..];
            match s.attachments.get(id) {
                Some(data) => (200, data.clone()),
                None => refuse(404, json!({ "Code": 2501 })),
            }
        }
        ("PUT", "/mail/v4/messages/label" | "/mail/v4/messages/unlabel") => {
            let responses: Vec<Value> = body["IDs"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|id| json!({ "ID": id, "Response": { "Code": 1000 } }))
                .collect();
            ok(json!({ "Responses": responses }))
        }
        ("PUT", _) => ok(json!({})),
        _ => refuse(404, json!({ "Code": 2501, "Error": "No such route" })),
    }
}

fn fake() -> Fake<impl PGPProviderSync> {
    Fake::new(proton_crypto_account::proton_crypto::new_pgp_provider())
}

impl<P: PGPProviderSync> Fake<P> {
    fn new(pgp: P) -> Fake<P> {
        let keys = make_keys(&pgp);
        let verifier: SRPVerifierB64 =
            SRPAuth::generate_verifier(&RPGPVerifier::default(), PASSWORD, None, MODULUS)
                .unwrap()
                .into();
        let state = Arc::new(Mutex::new(State {
            log: Vec::new(),
            verifier,
            srp: None,
            two_factor: 0,
            password_mode: 1,
            human_check: false,
            access: String::new(),
            refresh: String::new(),
            rotations: 0,
            user_key: serde_json::to_value(&keys.user).unwrap(),
            address_key: serde_json::to_value(&keys.address).unwrap(),
            friend_key: keys.friend_public.clone(),
            messages: Vec::new(),
            attachments: HashMap::new(),
            latest: "event-1".into(),
            events: HashMap::new(),
        }));
        let shared = state.clone();
        let base = serve(Arc::new(move |seen| handle(&shared, seen)));
        Fake {
            base,
            state,
            keys,
            pgp,
        }
    }

    fn account(&self, id: &str) -> Account {
        Account {
            id: AccountId(id.into()),
            label: "Proton".into(),
            name: "Me".into(),
            email: "me@proton.me".into(),
            aliases: vec![],
            protocol: Protocol::ProtonApi {
                api: Some(self.base.clone()),
            },
            auth: crate::accounts::Auth::Password,
            color: None,
            signature: None,
            keep_days: None,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn encrypt(&self, data: &[u8]) -> String {
        let message = self
            .pgp
            .new_encryptor()
            .with_encryption_key(&self.keys.address_public)
            .encrypt(data)
            .unwrap();
        String::from_utf8(message.armor().unwrap()).unwrap()
    }

    /// Adds a message; its attachment, if any, is encrypted as Proton keeps one.
    fn add_message(
        &self,
        id: &str,
        labels: &[&str],
        unread: bool,
        body: &str,
        attachment: Option<(&str, &[u8])>,
    ) {
        let mut attachments = Vec::new();
        if let Some((name, data)) = attachment {
            let message = self
                .pgp
                .new_encryptor()
                .with_encryption_key(&self.keys.address_public)
                .encrypt(data)
                .unwrap();
            let att_id = format!("{id}-att");
            self.state()
                .attachments
                .insert(att_id.clone(), message.as_data_packet().to_vec());
            attachments.push(json!({
                "ID": att_id,
                "Name": name,
                "Size": data.len(),
                "MIMEType": "text/plain",
                "Disposition": "attachment",
                "Headers": {},
                "KeyPackets": STANDARD.encode(message.as_key_packets()),
            }));
        }
        let message = json!({
            "ID": id,
            "AddressID": "addr-1",
            "ConversationID": format!("conv-{id}"),
            "LabelIDs": labels,
            "ExternalID": format!("{id}@example.com"),
            "Subject": format!("Subject {id}"),
            "Sender": { "Name": "Jane", "Address": "jane@example.com" },
            "ToList": [{ "Name": "Me", "Address": "me@proton.me" }],
            "CCList": [],
            "BCCList": [],
            "ReplyTos": [],
            "Time": 1_700_000_000,
            "Size": body.len(),
            "Unread": i32::from(unread),
            "IsReplied": 0,
            "IsRepliedAll": 0,
            "IsForwarded": 0,
            "NumAttachments": attachments.len(),
            "Header": format!(
                "From: Jane <jane@example.com>\r\nTo: Me <me@proton.me>\r\nSubject: Subject {id}\r\nMessage-ID: <{id}@example.com>\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\nContent-Type: multipart/alternative; boundary=\"old\"\r\n"
            ),
            "Body": self.encrypt(body.as_bytes()),
            "MIMEType": "text/html",
            "Attachments": attachments,
        });
        let mut state = self.state();
        state.messages.retain(|m| m["ID"] != json!(id));
        state.messages.push(message);
    }

    fn seen(&self, method: &str, path: &str) -> Vec<Seen> {
        self.state()
            .log
            .iter()
            .filter(|s| s.method == method && s.path == path)
            .cloned()
            .collect()
    }

    /// Opens what a send package encrypted for a recipient or in the clear.
    fn open_package(&self, package: &Value, email: &str) -> String {
        let data = STANDARD.decode(package["Body"].as_str().unwrap()).unwrap();
        let recipient = &package["Addresses"][email];
        let session = if recipient["Type"] == json!(INTERNAL) {
            let packet = STANDARD
                .decode(recipient["BodyKeyPacket"].as_str().unwrap())
                .unwrap();
            self.pgp
                .new_decryptor()
                .with_decryption_key(&self.keys.friend_private)
                .decrypt_session_key(&packet)
                .unwrap()
        } else {
            let key = STANDARD
                .decode(package["BodyKey"]["Key"].as_str().unwrap())
                .unwrap();
            self.pgp
                .session_key_import(&key, SessionKeyAlgorithm::Aes256)
                .unwrap()
        };
        let plain = self
            .pgp
            .new_decryptor()
            .with_session_key(session)
            .decrypt(&data, DataEncoding::Bytes)
            .unwrap()
            .into_vec();
        String::from_utf8(plain).unwrap()
    }
}

fn secrets() -> (tempfile::TempDir, Secrets) {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Secrets::File(dir.path().join("secrets.json"));
    (dir, secrets)
}

fn sign_in_form() -> SignIn {
    SignIn {
        password: PASSWORD.into(),
        ..SignIn::default()
    }
}

fn mailbox(store: &Store, account: &AccountId, remote: &str) -> MailboxId {
    store
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .find(|m| m.remote == remote)
        .unwrap()
        .id
}

fn in_boxes(store: &Store, message: MessageId) -> Vec<MailboxId> {
    let mut boxes: Vec<MailboxId> = store
        .memberships(message)
        .unwrap()
        .into_iter()
        .map(|(m, _)| m)
        .collect();
    boxes.sort();
    boxes
}

#[test]
fn signs_in_syncs_reads_changes_and_sends() {
    let fake = fake();
    fake.add_message(
        "m1",
        &["0", "5"],
        true,
        "<p>Hello from Proton</p>",
        Some(("notes.txt", b"attached words")),
    );
    fake.add_message(
        "m2",
        &["folder-1", "label-1", "10", "5"],
        false,
        "Receipt",
        None,
    );
    fake.add_message("m3", &["3"], false, "Gone soon", None);
    let account = fake.account("e2e");
    let (_dir, secrets) = secrets();

    sign_in(&account, &secrets, &sign_in_form()).unwrap();
    let get = |kind| secrets.get(&account.id, kind);
    assert_eq!(get(secrets::Kind::Password).as_deref(), Some(PASSWORD));
    assert_eq!(get(secrets::Kind::SessionUid).as_deref(), Some("uid-1"));
    assert_eq!(
        get(secrets::Kind::RefreshToken),
        Some(fake.state().refresh.clone())
    );
    assert!(get(secrets::Kind::KeyPassphrase).is_some());
    assert_eq!(get(secrets::Kind::MailboxPassword), None);
    // Monomail says who it is, and only that.
    let info = &fake.seen("POST", "/auth/v4/info")[0];
    assert_eq!(
        info.header("x-pm-appversion"),
        Some(api::app_version().as_str())
    );

    let store = Store::memory().unwrap();
    let mut proton = Proton::connect(&account, &secrets, fake.pgp.clone()).unwrap();
    let mut shown = 0;
    let report = proton.sync(&store, &mut || shown += 1).unwrap();
    assert!(report.new.is_empty());
    assert!(shown >= 2, "the window hears as parts arrive");

    let names: Vec<(String, bool)> = store
        .mailboxes(Some(&account.id))
        .unwrap()
        .into_iter()
        .map(|m| (m.path, m.is_label))
        .collect();
    for wanted in [
        "Inbox", "Sent", "Drafts", "Archive", "Trash", "All Mail", "Receipts",
    ] {
        assert!(
            names.contains(&(wanted.to_string(), false)),
            "{wanted} in {names:?}"
        );
    }
    assert!(names.contains(&("Work".to_string(), true)));

    let id = |remote: &str| store.by_remote(&account.id, remote).unwrap().unwrap();
    let (m1, m2, m3) = (id("m1"), id("m2"), id("m3"));
    let (inbox, all, archive, trash, work, receipts) = (
        mailbox(&store, &account.id, INBOX),
        mailbox(&store, &account.id, ALL_MAIL),
        mailbox(&store, &account.id, ARCHIVE),
        mailbox(&store, &account.id, TRASH),
        mailbox(&store, &account.id, "label-1"),
        mailbox(&store, &account.id, "folder-1"),
    );
    let mut expected = vec![inbox, all];
    expected.sort();
    assert_eq!(in_boxes(&store, m1), expected);
    let mut expected = vec![receipts, work, all];
    expected.sort();
    assert_eq!(in_boxes(&store, m2), expected);
    assert_eq!(in_boxes(&store, m3), vec![trash]);
    assert!(!store.flags(m1).unwrap().seen);
    assert!(store.flags(m2).unwrap().flagged);

    // Bodies arrive decrypted, attachments and all.
    let (raw, complete) = store.raw(m1).unwrap();
    assert!(complete);
    let parsed = mime::parse(&raw).unwrap();
    assert_eq!(parsed.subject, "Subject m1");
    assert_eq!(parsed.html.as_deref(), Some("<p>Hello from Proton</p>"));
    assert_eq!(parsed.attachments[0].name, "notes.txt");
    assert_eq!(mime::attachment(&raw, 0).unwrap(), b"attached words");

    // Changes go to Proton's actions.
    proton
        .apply(
            &store,
            &Op::Flags {
                message: m1,
                set: FlagChange {
                    seen: Some(true),
                    flagged: Some(true),
                    ..FlagChange::default()
                },
            },
        )
        .unwrap();
    assert_eq!(
        fake.seen("PUT", "/mail/v4/messages/read")[0].json(),
        json!({ "IDs": ["m1"] })
    );
    assert_eq!(
        fake.seen("PUT", "/mail/v4/messages/label")[0].json(),
        json!({ "LabelID": STARRED, "IDs": ["m1"] })
    );
    proton
        .apply(
            &store,
            &Op::Move {
                message: m1,
                from: inbox,
                to: archive,
            },
        )
        .unwrap();
    assert_eq!(
        fake.seen("PUT", "/mail/v4/messages/label")[1].json(),
        json!({ "LabelID": ARCHIVE, "IDs": ["m1"] })
    );
    proton
        .apply(
            &store,
            &Op::Label {
                message: m2,
                mailbox: work,
                add: false,
            },
        )
        .unwrap();
    assert_eq!(
        fake.seen("PUT", "/mail/v4/messages/unlabel")[0].json(),
        json!({ "LabelID": "label-1", "IDs": ["m2"] })
    );
    proton.apply(&store, &Op::Destroy { message: m3 }).unwrap();
    assert_eq!(
        fake.seen("PUT", "/mail/v4/messages/delete")[0].json(),
        json!({ "IDs": ["m3"] })
    );

    // Events: one deleted, one changed, one new.
    fake.add_message("m2", &["folder-1", "5"], true, "Receipt", None);
    fake.add_message("m4", &["0", "5"], true, "<p>New</p>", None);
    fake.state().messages.retain(|m| m["ID"] != json!("m3"));
    fake.state().events.insert(
        "event-1".into(),
        json!({ "EventID": "event-2", "More": 0, "Messages": [
            { "ID": "m3", "Action": 0 },
            { "ID": "m2", "Action": 3 },
            { "ID": "m4", "Action": 1 },
        ] }),
    );
    let report = proton.sync(&store, &mut || {}).unwrap();
    let m4 = id("m4");
    assert_eq!(report.new, vec![m4]);
    assert_eq!(store.by_remote(&account.id, "m3").unwrap(), None);
    assert!(!store.flags(m2).unwrap().seen);
    assert!(!in_boxes(&store, m2).contains(&work));
    assert!(
        store.raw(m4).unwrap().1,
        "a new message's body comes with it"
    );
    assert_eq!(
        store.sync_state(&account.id, None).unwrap().as_deref(),
        Some("event-2")
    );

    // An expired token is refreshed once, and the new session kept.
    fake.state().access = "expired".into();
    proton.fetch(&store, m1).unwrap();
    assert_eq!(
        get(secrets::Kind::RefreshToken),
        Some(fake.state().refresh.clone())
    );

    // Sending: one Proton recipient, two outside, and an attachment.
    let raw = mail_builder::MessageBuilder::new()
        .from(("Me", "me@proton.me"))
        .to(vec![
            ("Friend", "friend@proton.me"),
            ("Ext", "ext@example.com"),
        ])
        .subject("Hi")
        .text_body("Hello both")
        .attachment("text/plain", "a.txt", &b"file words"[..])
        .write_to_vec()
        .unwrap();
    let envelope = Envelope {
        from: "me@proton.me".into(),
        to: vec![
            "friend@proton.me".into(),
            "ext@example.com".into(),
            "hidden@example.com".into(),
        ],
    };
    assert_eq!(
        proton.send(&store, &raw, &envelope).unwrap(),
        Filed::ByServer
    );
    let draft = fake
        .seen("POST", "/mail/v4/messages")
        .into_iter()
        .find(|s| s.header("x-http-method-override").is_none())
        .unwrap()
        .json();
    assert_eq!(
        draft["Message"]["BCCList"][0]["Address"],
        json!("hidden@example.com")
    );
    assert_eq!(draft["Message"]["MIMEType"], json!("text/plain"));
    // The draft Proton keeps is encrypted to the sender's own key.
    let kept = fake
        .pgp
        .new_decryptor()
        .with_decryption_key(&fake.keys.address_private)
        .decrypt(
            draft["Message"]["Body"].as_str().unwrap(),
            DataEncoding::Armor,
        )
        .unwrap()
        .into_vec();
    assert_eq!(kept, b"Hello both");
    let upload =
        String::from_utf8_lossy(&fake.seen("POST", "/mail/v4/attachments")[0].body).into_owned();
    assert!(upload.contains("draft-1") && upload.contains("a.txt"));
    let sent = fake.seen("POST", "/mail/v4/messages/draft-1")[0].json();
    let package = &sent["Packages"][0];
    assert_eq!(package["Type"], json!(INTERNAL | CLEAR));
    assert_eq!(
        package["Addresses"]["friend@proton.me"]["Type"],
        json!(INTERNAL)
    );
    assert_eq!(
        package["Addresses"]["ext@example.com"]["Type"],
        json!(CLEAR)
    );
    assert_eq!(
        package["Addresses"]["hidden@example.com"]["Type"],
        json!(CLEAR)
    );
    assert!(
        package["Addresses"]["friend@proton.me"]["AttachmentKeyPackets"]["upload-1"].is_string()
    );
    assert!(package["AttachmentKeys"]["upload-1"]["Key"].is_string());
    assert_eq!(fake.open_package(package, "friend@proton.me"), "Hello both");
    assert_eq!(fake.open_package(package, "ext@example.com"), "Hello both");

    // The watcher sees the next event.
    fake.state().latest = "event-2".into();
    fake.state().events.insert(
        "event-2".into(),
        json!({ "EventID": "event-3", "More": 0, "Messages": [{ "ID": "m4", "Action": 3 }] }),
    );
    assert!(proton.wait(Duration::ZERO).unwrap());
    assert!(!proton.wait(Duration::ZERO).unwrap());
}

#[test]
fn a_saved_session_resumes_without_the_password() {
    let fake = fake();
    let account = fake.account("resume");
    let (_dir, secrets) = secrets();
    sign_in(&account, &secrets, &sign_in_form()).unwrap();
    // As after a restart: nothing in memory, the session in the keychain.
    Api::new(base(&account), &session_key(&account)).set_tokens(None);
    secrets.remove(&account.id, secrets::Kind::Password);
    let before = fake.seen("POST", "/auth/v4").len();
    Proton::connect(&account, &secrets, fake.pgp.clone()).unwrap();
    assert_eq!(fake.seen("POST", "/auth/v4").len(), before);
    assert_eq!(fake.seen("POST", "/auth/v4/refresh").len(), 1);
    assert_eq!(
        secrets.get(&account.id, secrets::Kind::RefreshToken),
        Some(fake.state().refresh.clone())
    );
}

#[test]
fn two_factor_asks_for_its_code() {
    let fake = fake();
    fake.state().two_factor = 1;
    let account = fake.account("totp");
    let (_dir, secrets) = secrets();
    let error = sign_in(&account, &secrets, &sign_in_form()).unwrap_err();
    assert_eq!(error.code, ErrorCode::Auth);
    assert_eq!(Wanted::of(&error), Some(Wanted::Code));
    // The half-made session is ended, and nothing is kept.
    assert_eq!(fake.seen("DELETE", "/auth/v4").len(), 1);
    assert_eq!(secrets.get(&account.id, secrets::Kind::Password), None);

    let form = SignIn {
        totp: Some("000000".into()),
        ..sign_in_form()
    };
    assert_eq!(
        sign_in(&account, &secrets, &form).unwrap_err().code,
        ErrorCode::Auth
    );
    let form = SignIn {
        totp: Some(" 123456 ".into()),
        ..sign_in_form()
    };
    sign_in(&account, &secrets, &form).unwrap();
    assert!(
        secrets
            .get(&account.id, secrets::Kind::SessionUid)
            .is_some()
    );
}

#[test]
fn security_keys_point_to_bridge() {
    let fake = fake();
    fake.state().two_factor = 2;
    let account = fake.account("fido");
    let (_dir, secrets) = secrets();
    let error = sign_in(&account, &secrets, &sign_in_form()).unwrap_err();
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert!(error.message.contains("Bridge"));
}

#[test]
fn a_human_check_is_done_in_the_browser_then_retried() {
    let fake = fake();
    fake.state().human_check = true;
    let account = fake.account("human");
    let (_dir, secrets) = secrets();
    let error = sign_in(&account, &secrets, &sign_in_form()).unwrap_err();
    let Some(Wanted::HumanCheck(link)) = Wanted::of(&error) else {
        panic!("{error:?} asks for no human check");
    };
    assert!(link.starts_with("https://verify.proton.me/?"), "{link}");
    let form = SignIn {
        verified: Some(link),
        ..sign_in_form()
    };
    sign_in(&account, &secrets, &form).unwrap();
    let tried = fake.seen("POST", "/auth/v4");
    let last = tried.last().unwrap();
    assert_eq!(
        last.header("x-pm-human-verification-token"),
        Some("hv-token")
    );
    assert_eq!(
        last.header("x-pm-human-verification-token-type"),
        Some("captcha")
    );
}

#[test]
fn two_password_mode_needs_the_mailbox_password() {
    let fake = fake();
    fake.state().password_mode = 2;
    let account = fake.account("two");
    let (_dir, secrets) = secrets();
    let error = sign_in(&account, &secrets, &sign_in_form()).unwrap_err();
    assert_eq!(Wanted::of(&error), Some(Wanted::MailboxPassword));
    // Here the made-up keys open with the same password, as the mailbox one.
    let form = SignIn {
        mailbox_password: Some("wrong".into()),
        ..sign_in_form()
    };
    assert_eq!(
        sign_in(&account, &secrets, &form).unwrap_err().code,
        ErrorCode::Auth
    );
    let form = SignIn {
        mailbox_password: Some(PASSWORD.into()),
        ..sign_in_form()
    };
    sign_in(&account, &secrets, &form).unwrap();
    assert_eq!(
        secrets
            .get(&account.id, secrets::Kind::MailboxPassword)
            .as_deref(),
        Some(PASSWORD)
    );
}

#[test]
fn mail_adds_a_proton_account_offline() {
    let fake = fake();
    let dir = tempfile::tempdir().unwrap();
    let mail = crate::service::Mail::offline(dir.path(), Store::memory().unwrap());
    let mut account = fake.account("");
    account.id = AccountId(String::new());
    let added = mail.add_account(account, PASSWORD).unwrap();
    assert_eq!(added.id.0, "me");
    assert_eq!(
        crate::service::Mail::protocol_name(&added),
        "Proton (experimental)"
    );
    assert_eq!(mail.accounts(), vec![added]);
    let mut wrong = fake.account("");
    wrong.email = "me@proton.me".into();
    wrong.id = AccountId(String::new());
    let error = mail.add_account(wrong, "nope").unwrap_err();
    assert_eq!(error.code, ErrorCode::Auth);
    assert_eq!(mail.accounts().len(), 1);
}
