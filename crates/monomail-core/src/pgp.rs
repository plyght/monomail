//! OpenPGP: a keyring kept in a folder, keys learnt from Autocrypt headers,
//! and PGP/MIME (RFC 3156) on raw RFC 5322 messages, built on rPGP.
//!
//! The keyring holds our own secret keys (`secret/<FINGERPRINT>.asc`, as
//! armored, passphrase-protected or not) and other people's public keys
//! (`public/<FINGERPRINT>.asc`). Passphrases are never stored: whoever
//! decrypts or signs passes a [`Passphrase`] that is asked only for the key
//! it needs.

use crate::model::{Address, Security};
use crate::{Error, ErrorCode, Result};
use base64::Engine as _;
use pgp::composed::{
    ArmorOptions, CleartextSignedMessage, Deserializable, DetachedSignature, EncryptionCaps, Esk,
    KeyType, Message, MessageBuilder, PublicOrSecret, SecretKeyParamsBuilder, SignedKeyDetails,
    SignedPublicKey, SignedPublicSubKey, SignedSecretKey, SubkeyParamsBuilder,
};
use pgp::crypto::ecc_curve::ECCCurve;
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::packet::{Signature, SignatureType};
use pgp::ser::Serialize as _;
use pgp::types::{KeyDetails, Password, SecretParams, VerifyingKey};
use rand_core::OsRng;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Asked for a secret key's passphrase when one is needed; `None` skips the
/// key. Monomail never stores what it returns.
pub type Passphrase<'a> = &'a dyn Fn(&KeyInfo) -> Option<String>;

/// A key as the settings and the MCP tools list it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KeyInfo {
    /// Upper-case hex, no spaces.
    pub fingerprint: String,
    pub user_ids: Vec<String>,
    /// The addresses in the user IDs, lower-cased.
    pub emails: Vec<String>,
    /// Seconds since the epoch.
    pub created: i64,
    /// Whether it's one of our own keys, with its secret part.
    pub secret: bool,
    /// Whether the secret part needs a passphrase.
    pub protected: bool,
    pub can_encrypt: bool,
    pub can_sign: bool,
}

/// Our key and its passphrase, for signing.
pub struct Signer<'a> {
    pub key: &'a SignedSecretKey,
    pub passphrase: Option<String>,
}

impl Signer<'_> {
    fn password(&self) -> Password {
        self.passphrase
            .clone()
            .map(Password::from)
            .unwrap_or_default()
    }
}

/// Keys kept in a folder.
#[derive(Clone, Debug)]
pub struct Keyring {
    dir: PathBuf,
}

/// The keyring's contents, read for one operation.
struct Loaded {
    secrets: Vec<SignedSecretKey>,
    /// Other people's keys: never one we hold the secret of.
    publics: Vec<SignedPublicKey>,
}

impl Loaded {
    /// Every public key: ours and everyone else's.
    fn all_public(&self) -> Vec<SignedPublicKey> {
        self.secrets
            .iter()
            .map(SignedSecretKey::to_public_key)
            .chain(self.publics.iter().cloned())
            .collect()
    }
}

fn pgp_error(e: impl std::fmt::Display) -> Error {
    Error::invalid(format!("OpenPGP: {e}"))
}

fn fingerprint_of(key: &impl KeyDetails) -> String {
    format!("{:X}", key.fingerprint())
}

/// The address in a user ID such as `Ann Lee <ann@example.com>`.
fn email_of(user_id: &str) -> Option<String> {
    let email = match (user_id.rfind('<'), user_id.rfind('>')) {
        (Some(start), Some(end)) if start < end => &user_id[start + 1..end],
        _ => user_id,
    };
    let email = email.trim();
    email.contains('@').then(|| email.to_ascii_lowercase())
}

fn user_ids(details: &SignedKeyDetails) -> Vec<String> {
    details
        .users
        .iter()
        .map(|u| String::from_utf8_lossy(u.id.id()).into_owned())
        .collect()
}

fn has_email(key: &SignedPublicKey, email: &str) -> bool {
    let email = email.trim().to_ascii_lowercase();
    user_ids(&key.details)
        .iter()
        .any(|id| email_of(id).as_deref() == Some(email.as_str()))
}

/// What the self-signatures in `sigs` allow: (sign, encrypt), or `None`
/// when none of them carries key flags.
fn flags<'s>(sigs: impl Iterator<Item = &'s Signature>) -> Option<(bool, bool)> {
    let mut out: Option<(bool, bool)> = None;
    for sig in sigs {
        let f = sig.key_flags();
        if f.sign() || f.encrypt_comms() || f.encrypt_storage() || f.certify() {
            let (sign, encrypt) = out.unwrap_or_default();
            out = Some((
                sign || f.sign(),
                encrypt || f.encrypt_comms() || f.encrypt_storage(),
            ));
        }
    }
    out
}

fn primary_flags(key: &SignedPublicKey) -> (bool, bool) {
    let sigs = key
        .details
        .users
        .iter()
        .flat_map(|u| u.signatures.iter())
        .chain(key.details.direct_signatures.iter());
    flags(sigs).unwrap_or_else(|| {
        let alg = key.primary_key.algorithm();
        (alg.can_sign(), alg.can_encrypt())
    })
}

fn revoked(sub: &SignedPublicSubKey) -> bool {
    sub.signatures
        .iter()
        .any(|s| s.typ() == Some(SignatureType::SubkeyRevocation))
}

fn subkey_flags(sub: &SignedPublicSubKey) -> (bool, bool) {
    if revoked(sub) {
        return (false, false);
    }
    flags(sub.signatures.iter()).unwrap_or_else(|| {
        let alg = sub.key.algorithm();
        (alg.can_sign(), alg.can_encrypt())
    })
}

/// A component of a public key: the primary or a subkey.
#[derive(Clone, Copy)]
enum Part<'a> {
    Primary(&'a SignedPublicKey),
    Sub(&'a SignedPublicSubKey),
}

impl<'a> Part<'a> {
    fn all(key: &'a SignedPublicKey) -> impl Iterator<Item = Part<'a>> {
        std::iter::once(Part::Primary(key)).chain(key.public_subkeys.iter().map(Part::Sub))
    }

    fn as_verifying(&self) -> &dyn VerifyingKey {
        match self {
            Part::Primary(k) => *k,
            Part::Sub(k) => *k,
        }
    }

    fn issued(&self, sig: &Signature) -> bool {
        let key = self.as_verifying();
        let (id, fp) = (key.legacy_key_id(), key.fingerprint());
        sig.issuer_key_id().iter().any(|i| **i == id)
            || sig.issuer_fingerprint().iter().any(|f| **f == fp)
    }

    fn verify(&self, sig: &Signature, data: &[u8]) -> bool {
        match self {
            Part::Primary(k) => sig.verify(*k, data).is_ok(),
            Part::Sub(k) => sig.verify(*k, data).is_ok(),
        }
    }
}

/// The component to encrypt to: a valid encryption subkey, else the primary
/// when it may encrypt.
fn encryption_part(key: &SignedPublicKey) -> Option<Part<'_>> {
    key.public_subkeys
        .iter()
        .rev()
        .find(|s| subkey_flags(s).1 && s.key.algorithm().can_encrypt())
        .map(Part::Sub)
        .or_else(|| {
            (primary_flags(key).1 && key.primary_key.algorithm().can_encrypt())
                .then_some(Part::Primary(key))
        })
}

/// The secret component to sign with.
enum SignPart<'a> {
    Primary(&'a pgp::packet::SecretKey),
    Sub(&'a pgp::packet::SecretSubkey),
}

fn signing_part(key: &SignedSecretKey) -> Option<SignPart<'_>> {
    let public = key.to_public_key();
    if primary_flags(&public).0 && key.primary_key.algorithm().can_sign() {
        return Some(SignPart::Primary(&key.primary_key));
    }
    key.secret_subkeys
        .iter()
        .find(|s| {
            let as_public =
                SignedPublicSubKey::new(s.key.public_key().clone(), s.signatures.clone());
            subkey_flags(&as_public).0 && s.key.algorithm().can_sign()
        })
        .map(|s| SignPart::Sub(&s.key))
}

fn protected(key: &SignedSecretKey) -> bool {
    matches!(key.primary_key.secret_params(), SecretParams::Encrypted(_))
        || key
            .secret_subkeys
            .iter()
            .any(|s| matches!(s.key.secret_params(), SecretParams::Encrypted(_)))
}

fn info(public: &SignedPublicKey, secret: Option<&SignedSecretKey>) -> KeyInfo {
    let ids = user_ids(&public.details);
    let emails = ids.iter().filter_map(|id| email_of(id)).collect();
    KeyInfo {
        fingerprint: fingerprint_of(public),
        user_ids: ids,
        emails,
        created: i64::from(public.primary_key.created_at().as_secs()),
        secret: secret.is_some(),
        protected: secret.is_some_and(protected),
        can_encrypt: encryption_part(public).is_some(),
        can_sign: match secret {
            Some(secret) => signing_part(secret).is_some(),
            None => {
                primary_flags(public).0 || public.public_subkeys.iter().any(|s| subkey_flags(s).0)
            }
        },
    }
}

fn secret_info(key: &SignedSecretKey) -> KeyInfo {
    info(&key.to_public_key(), Some(key))
}

/// Writes a file only the user can read.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::write_atomically(path, bytes)
        .map_err(|e| Error::new(ErrorCode::Store, e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

impl Keyring {
    /// The keyring in `dir`, made if it isn't there.
    pub fn at(dir: impl Into<PathBuf>) -> Result<Keyring> {
        let dir = dir.into();
        for sub in ["secret", "public"] {
            std::fs::create_dir_all(dir.join(sub))
                .map_err(|e| Error::new(ErrorCode::Store, e.to_string()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Keyring { dir })
    }

    /// The app's keyring, in the support folder.
    pub fn in_support_dir() -> Result<Keyring> {
        let dir = crate::support_dir().ok_or_else(|| Error::not_found("no support folder"))?;
        Keyring::at(dir.join("pgp"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn load(&self) -> Result<Loaded> {
        let mut secrets: Vec<SignedSecretKey> = Vec::new();
        let mut publics: Vec<SignedPublicKey> = Vec::new();
        for (sub, secret) in [("secret", true), ("public", false)] {
            let Ok(entries) = std::fs::read_dir(self.dir.join(sub)) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "asc"))
                .collect();
            paths.sort();
            for path in paths {
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                if secret {
                    if let Ok((key, _)) = SignedSecretKey::from_string(&text) {
                        secrets.push(key);
                    }
                } else if let Ok((key, _)) = SignedPublicKey::from_string(&text) {
                    publics.push(key);
                }
            }
        }
        let own: Vec<String> = secrets
            .iter()
            .map(|k| fingerprint_of(&k.primary_key))
            .collect();
        publics.retain(|k| !own.contains(&fingerprint_of(k)));
        Ok(Loaded { secrets, publics })
    }

    /// Every key, ours first, newest first within each.
    pub fn list(&self) -> Result<Vec<KeyInfo>> {
        let loaded = self.load()?;
        let mut ours: Vec<KeyInfo> = loaded.secrets.iter().map(secret_info).collect();
        let mut theirs: Vec<KeyInfo> = loaded.publics.iter().map(|k| info(k, None)).collect();
        ours.sort_by_key(|k| -k.created);
        theirs.sort_by_key(|k| -k.created);
        ours.extend(theirs);
        Ok(ours)
    }

    fn store_public(&self, key: &SignedPublicKey) -> Result<KeyInfo> {
        key.verify_bindings().map_err(pgp_error)?;
        let fpr = fingerprint_of(key);
        if self.dir.join("secret").join(format!("{fpr}.asc")).exists() {
            // Ours already, secret part and all.
            return self.find(&fpr);
        }
        let armored = key
            .to_armored_string(ArmorOptions::default())
            .map_err(pgp_error)?;
        write_private(
            &self.dir.join("public").join(format!("{fpr}.asc")),
            armored.as_bytes(),
        )?;
        Ok(info(key, None))
    }

    fn store_secret(&self, key: &SignedSecretKey) -> Result<KeyInfo> {
        key.verify_bindings().map_err(pgp_error)?;
        let fpr = fingerprint_of(&key.primary_key);
        let armored = key
            .to_armored_string(ArmorOptions::default())
            .map_err(pgp_error)?;
        write_private(
            &self.dir.join("secret").join(format!("{fpr}.asc")),
            armored.as_bytes(),
        )?;
        let _ = std::fs::remove_file(self.dir.join("public").join(format!("{fpr}.asc")));
        Ok(secret_info(key))
    }

    /// Imports armored (or binary) keys, public or secret; a secret key
    /// keeps the passphrase it came with.
    pub fn import(&self, data: &[u8]) -> Result<Vec<KeyInfo>> {
        let (keys, _) = PublicOrSecret::from_reader_many(data).map_err(pgp_error)?;
        let mut out = Vec::new();
        for key in keys {
            out.push(match key.map_err(pgp_error)? {
                PublicOrSecret::Secret(key) => self.store_secret(&key)?,
                PublicOrSecret::Public(key) => self.store_public(&key)?,
            });
        }
        if out.is_empty() {
            return Err(Error::invalid("There's no OpenPGP key in that."));
        }
        Ok(out)
    }

    /// Makes a new key for `email`: Ed25519 for signing with a Curve25519
    /// subkey for encryption (v4, which every OpenPGP program reads).
    pub fn generate(
        &self,
        name: Option<&str>,
        email: &str,
        passphrase: Option<&str>,
    ) -> Result<KeyInfo> {
        if !email.contains('@') {
            return Err(Error::invalid(format!("{email} isn't an email address.")));
        }
        let user_id = match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => format!("{name} <{}>", email.trim()),
            None => format!("<{}>", email.trim()),
        };
        let passphrase = passphrase.filter(|p| !p.is_empty()).map(String::from);
        let mut sub = SubkeyParamsBuilder::default();
        sub.key_type(KeyType::ECDH(ECCCurve::Curve25519Legacy))
            .can_encrypt(EncryptionCaps::All)
            .passphrase(passphrase.clone());
        let sub = sub.build().map_err(pgp_error)?;
        let mut params = SecretKeyParamsBuilder::default();
        params
            .key_type(KeyType::Ed25519Legacy)
            .can_certify(true)
            .can_sign(true)
            .primary_user_id(user_id)
            .passphrase(passphrase)
            .preferred_symmetric_algorithms(
                vec![SymmetricKeyAlgorithm::AES256, SymmetricKeyAlgorithm::AES128].into(),
            )
            .preferred_hash_algorithms(vec![HashAlgorithm::Sha256, HashAlgorithm::Sha512].into())
            .subkey(sub);
        let key = params
            .build()
            .map_err(pgp_error)?
            .generate(OsRng)
            .map_err(pgp_error)?;
        self.store_secret(&key)
    }

    /// A key by fingerprint (or its tail, as a key ID is).
    pub fn find(&self, fingerprint: &str) -> Result<KeyInfo> {
        let wanted = fingerprint.replace(' ', "").to_ascii_uppercase();
        self.list()?
            .into_iter()
            .find(|k| !wanted.is_empty() && k.fingerprint.ends_with(&wanted))
            .ok_or_else(|| Error::not_found(format!("No key {fingerprint}.")))
    }

    /// Forgets a key, and its secret part if it's ours.
    pub fn remove(&self, fingerprint: &str) -> Result<()> {
        let fpr = self.find(fingerprint)?.fingerprint;
        for sub in ["secret", "public"] {
            let _ = std::fs::remove_file(self.dir.join(sub).join(format!("{fpr}.asc")));
        }
        Ok(())
    }

    /// The public half of a key, armored, by fingerprint or address.
    pub fn export_public(&self, fingerprint_or_email: &str) -> Result<String> {
        let loaded = self.load()?;
        let key = if fingerprint_or_email.contains('@') {
            pick(loaded.all_public(), fingerprint_or_email)
        } else {
            let fpr = self.find(fingerprint_or_email)?.fingerprint;
            loaded
                .all_public()
                .into_iter()
                .find(|k| fingerprint_of(k) == fpr)
        };
        key.ok_or_else(|| Error::not_found(format!("No key for {fingerprint_or_email}.")))?
            .to_armored_string(ArmorOptions::default())
            .map_err(pgp_error)
    }

    /// The key to encrypt to for `email`: someone's, or ours.
    pub fn public_key(&self, email: &str) -> Result<Option<SignedPublicKey>> {
        Ok(pick(self.load()?.all_public(), email))
    }

    /// Our secret key for `email`, newest first.
    pub fn secret_key(&self, email: &str) -> Result<Option<SignedSecretKey>> {
        let mut keys: Vec<SignedSecretKey> = self
            .load()?
            .secrets
            .into_iter()
            .filter(|k| has_email(&k.to_public_key(), email))
            .collect();
        keys.sort_by_key(|k| std::cmp::Reverse(k.primary_key.created_at().as_secs()));
        Ok(keys.into_iter().next())
    }

    /// For each address, whether we can encrypt to it: the composer's lock.
    pub fn has_keys(&self, emails: &[&str]) -> Result<Vec<(String, bool)>> {
        let all = self.load()?.all_public();
        Ok(emails
            .iter()
            .map(|e| (e.to_string(), pick(all.clone(), e).is_some()))
            .collect())
    }

    /// Info on our key for `email`, if we have one.
    pub fn own_key(&self, email: &str) -> Result<Option<KeyInfo>> {
        Ok(self.secret_key(email)?.as_ref().map(secret_info))
    }

    /// Our `Autocrypt:` header's value for mail from `email`: our key, cut
    /// to that address's user ID and the encryption subkey. The base64 has
    /// spaces in it so mail-builder's `Raw` header can wrap it.
    pub fn autocrypt_header(&self, email: &str, prefer_encrypt: bool) -> Result<String> {
        let key = self
            .secret_key(email)?
            .ok_or_else(|| Error::not_found(format!("No key of ours for {email}.")))?;
        let public = key.to_public_key();
        let email_lc = email.trim().to_ascii_lowercase();
        let users = public
            .details
            .users
            .iter()
            .filter(|u| {
                email_of(&String::from_utf8_lossy(u.id.id())).as_deref() == Some(email_lc.as_str())
            })
            .cloned()
            .collect();
        let subkeys = encryption_part(&public)
            .and_then(|p| match p {
                Part::Sub(s) => Some(vec![s.clone()]),
                Part::Primary(_) => None,
            })
            .unwrap_or_default();
        let minimal = SignedPublicKey {
            primary_key: public.primary_key.clone(),
            details: SignedKeyDetails::new(
                public.details.revocation_signatures.clone(),
                public.details.direct_signatures.clone(),
                users,
                Vec::new(),
            ),
            public_subkeys: subkeys,
        };
        let bytes = minimal.to_bytes().map_err(pgp_error)?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let chunks: Vec<&str> = b64
            .as_bytes()
            .chunks(72)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect();
        let prefer = if prefer_encrypt {
            " prefer-encrypt=mutual;"
        } else {
            ""
        };
        Ok(format!(
            "addr={email_lc};{prefer} keydata={}",
            chunks.join(" ")
        ))
    }

    /// Learns the sender's key from a raw message's `Autocrypt:` header,
    /// when its address is the From address. Returns the key it stored.
    pub fn learn_autocrypt(&self, raw: &[u8]) -> Result<Option<KeyInfo>> {
        let (fields, _) = split(&to_crlf(raw));
        let autocrypt: Vec<&Field> = fields.iter().filter(|f| f.is("autocrypt")).collect();
        // Autocrypt 1.1: more than one header means none counts.
        let [header] = autocrypt.as_slice() else {
            return Ok(None);
        };
        let Some(from) = fields
            .iter()
            .find(|f| f.is("from"))
            .and_then(|f| Address::parse_list(&f.value()).into_iter().next())
        else {
            return Ok(None);
        };
        let Some((addr, key)) = parse_autocrypt(&header.value()) else {
            return Ok(None);
        };
        if !addr.eq_ignore_ascii_case(from.email.trim()) {
            return Ok(None);
        }
        if self
            .load()?
            .secrets
            .iter()
            .any(|s| fingerprint_of(&s.primary_key) == fingerprint_of(&key))
        {
            return Ok(None);
        }
        self.store_public(&key).map(Some)
    }

    /// Signs and/or encrypts a built message for sending: to every
    /// recipient's key and to ours for `from`, so the Sent copy stays
    /// readable. Fails naming the recipients we have no key for.
    pub fn protect(
        &self,
        raw: &[u8],
        from: &str,
        recipients: &[String],
        sign: bool,
        encrypt: bool,
        passphrase: Passphrase<'_>,
    ) -> Result<Vec<u8>> {
        if !sign && !encrypt {
            return Ok(raw.to_vec());
        }
        let own = self.secret_key(from)?;
        let signer = match (&own, sign) {
            (Some(key), true) => {
                let pass = if protected(key) {
                    Some(passphrase(&secret_info(key)).ok_or_else(|| {
                        Error::new(ErrorCode::Auth, "Signing needs your key's passphrase.")
                    })?)
                } else {
                    None
                };
                Some(Signer {
                    key,
                    passphrase: pass,
                })
            }
            (None, true) => {
                return Err(Error::not_found(format!(
                    "No key of yours for {from} to sign with."
                )));
            }
            _ => None,
        };
        if !encrypt {
            let signer = signer.ok_or_else(|| Error::not_found("No key to sign with."))?;
            return self::sign(raw, &signer);
        }
        let all = self.load()?.all_public();
        let mut keys = Vec::new();
        let mut missing = Vec::new();
        for r in recipients {
            match pick(all.clone(), r) {
                Some(k) => keys.push(k),
                None => missing.push(r.clone()),
            }
        }
        if !missing.is_empty() {
            return Err(Error::not_found(format!(
                "No key to encrypt to {}.",
                missing.join(", ")
            )));
        }
        if let Some(own) = &own {
            keys.push(own.to_public_key());
        }
        let refs: Vec<&SignedPublicKey> = keys.iter().collect();
        self::encrypt(raw, &refs, signer.as_ref(), false)
    }
}

/// The newest key holding `email` that can be encrypted to.
fn pick(keys: Vec<SignedPublicKey>, email: &str) -> Option<SignedPublicKey> {
    keys.into_iter()
        .filter(|k| has_email(k, email) && encryption_part(k).is_some())
        .max_by_key(|k| k.primary_key.created_at().as_secs())
}

/// The address and key in an `Autocrypt:` header's value.
pub fn parse_autocrypt(value: &str) -> Option<(String, SignedPublicKey)> {
    let mut addr = None;
    let mut keydata = None;
    for attr in value.split(';') {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        let (name, val) = attr.split_once('=')?;
        match name.trim().to_ascii_lowercase().as_str() {
            "addr" => addr = Some(val.trim().to_ascii_lowercase()),
            "keydata" => {
                keydata = Some(
                    val.chars()
                        .filter(|c| !c.is_whitespace())
                        .collect::<String>(),
                )
            }
            "prefer-encrypt" => {}
            n if n.starts_with('_') => {}
            // An unknown critical attribute: the header must be ignored.
            _ => return None,
        }
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(keydata?)
        .ok()?;
    let key = SignedPublicKey::from_bytes(bytes.as_slice()).ok()?;
    key.verify_bindings().ok()?;
    Some((addr?, key))
}

// ---- Raw message plumbing -------------------------------------------------

/// `raw` with every line ending CRLF.
fn to_crlf(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 32);
    let mut prev = 0u8;
    for &b in raw {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    out
}

/// A header field as it stood, folding and CRLF included.
#[derive(Clone, Debug)]
struct Field {
    name: String,
    raw: Vec<u8>,
}

impl Field {
    fn new(name: &str, value: &str) -> Field {
        Field {
            name: name.to_string(),
            raw: format!("{name}: {value}\r\n").into_bytes(),
        }
    }

    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    fn is_content(&self) -> bool {
        let n = self.name.to_ascii_lowercase();
        n.starts_with("content-") || n == "mime-version"
    }

    /// The value, unfolded and trimmed.
    fn value(&self) -> String {
        let text = String::from_utf8_lossy(&self.raw);
        let value = text.split_once(':').map_or("", |(_, v)| v);
        value.replace("\r\n", "").trim().to_string()
    }
}

/// A CRLF message's header fields and body.
fn split(data: &[u8]) -> (Vec<Field>, Vec<u8>) {
    let (head, body) = if data.starts_with(b"\r\n") {
        (&data[..0], &data[2..])
    } else {
        match find(data, b"\r\n\r\n") {
            Some(i) => (&data[..i + 2], &data[i + 4..]),
            None => (data, &data[data.len()..]),
        }
    };
    let mut fields: Vec<Field> = Vec::new();
    for line in head.split_inclusive(|&b| b == b'\n') {
        if matches!(line.first(), Some(b' ' | b'\t')) {
            if let Some(last) = fields.last_mut() {
                last.raw.extend_from_slice(line);
            }
            continue;
        }
        let name = line
            .iter()
            .position(|&b| b == b':')
            .map(|i| String::from_utf8_lossy(&line[..i]).trim().to_string());
        if let Some(name) = name {
            fields.push(Field {
                name,
                raw: line.to_vec(),
            });
        }
    }
    (fields, body.to_vec())
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A Content-Type's `type/subtype`, lower-cased, and its parameters.
fn content_type(fields: &[Field]) -> (String, Vec<(String, String)>) {
    let Some(value) = fields
        .iter()
        .find(|f| f.is("content-type"))
        .map(Field::value)
    else {
        return ("text/plain".into(), Vec::new());
    };
    let mut pieces = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            ';' if !quoted => pieces.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    pieces.push(current);
    let mime = pieces
        .first()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let params = pieces
        .iter()
        .skip(1)
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((
                k.trim().to_ascii_lowercase(),
                v.trim().trim_matches('"').to_string(),
            ))
        })
        .collect();
    (mime, params)
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// The bodies of a CRLF multipart's parts, each without the CRLF that
/// belongs to the delimiter after it.
fn parts(body: &[u8], boundary: &str) -> Vec<Vec<u8>> {
    let delimiter = format!("--{boundary}");
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut pos = 0;
    while pos < body.len() {
        let end = find(&body[pos..], b"\r\n").map_or(body.len(), |i| pos + i);
        let line = &body[pos..end];
        let trimmed = line.trim_ascii_end();
        let next = (end + 2).min(body.len());
        if trimmed.starts_with(delimiter.as_bytes()) {
            let rest = &trimmed[delimiter.len()..];
            if rest.is_empty() || rest == b"--" {
                if let Some(s) = start {
                    // The CRLF before a delimiter is the delimiter's.
                    out.push(body[s..pos.saturating_sub(2).max(s)].to_vec());
                }
                if rest == b"--" {
                    return out;
                }
                start = Some(next);
            }
        }
        pos = next;
    }
    out
}

fn boundary() -> String {
    format!(
        "=-mm-{:016x}{:08x}",
        rand::random::<u64>(),
        rand::random::<u32>()
    )
}

fn write_fields(out: &mut Vec<u8>, fields: &[Field]) {
    for f in fields {
        out.extend_from_slice(&f.raw);
        if !f.raw.ends_with(b"\r\n") {
            out.extend_from_slice(b"\r\n");
        }
    }
}

/// Headers that protected headers (draft-autocrypt-lamps-protected-headers)
/// copy into the encrypted part.
const PROTECTED: &[&str] = &[
    "subject",
    "from",
    "to",
    "cc",
    "reply-to",
    "date",
    "message-id",
    "in-reply-to",
    "references",
];

/// The original message's body as a MIME entity: its Content-* headers
/// (`text/plain` when it had none) and the body.
fn entity(fields: &[Field], body: &[u8], protected: bool) -> Vec<u8> {
    let mut content: Vec<Field> = fields
        .iter()
        .filter(|f| f.is_content() && !f.is("mime-version"))
        .cloned()
        .collect();
    if !content.iter().any(|f| f.is("content-type")) {
        content.insert(
            0,
            Field::new("Content-Type", "text/plain; charset=us-ascii"),
        );
    }
    let mut out = Vec::new();
    if protected {
        for f in &mut content {
            if f.is("content-type") {
                let value = f.value();
                *f = Field::new(
                    "Content-Type",
                    &format!("{value}; protected-headers=\"v1\""),
                );
            }
        }
        let copies: Vec<Field> = fields
            .iter()
            .filter(|f| PROTECTED.iter().any(|p| f.is(p)))
            .cloned()
            .collect();
        write_fields(&mut out, &content);
        write_fields(&mut out, &copies);
    } else {
        write_fields(&mut out, &content);
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

// ---- Producing PGP/MIME ---------------------------------------------------

/// Encrypts a raw message to `recipients` (add our own key to keep Sent
/// readable) as RFC 3156 multipart/encrypted, signing inside the encryption
/// (RFC 3156 §6.2) when `signer` is given. The routing headers stay outside;
/// the body and a copy of the headers go inside. `hide_subject` puts "..."
/// in the outer Subject.
pub fn encrypt(
    raw: &[u8],
    recipients: &[&SignedPublicKey],
    signer: Option<&Signer<'_>>,
    hide_subject: bool,
) -> Result<Vec<u8>> {
    if recipients.is_empty() {
        return Err(Error::invalid("Nobody to encrypt to."));
    }
    let (fields, body) = split(&to_crlf(raw));
    let inner = entity(&fields, &body, true);

    let mut builder =
        MessageBuilder::from_bytes("", inner).seipd_v1(OsRng, SymmetricKeyAlgorithm::AES256);
    for key in recipients {
        let part = encryption_part(key).ok_or_else(|| {
            Error::invalid(format!("Key {} can't encrypt.", fingerprint_of(*key)))
        })?;
        match part {
            Part::Primary(k) => builder.encrypt_to_key(OsRng, k),
            Part::Sub(k) => builder.encrypt_to_key(OsRng, k),
        }
        .map_err(pgp_error)?;
    }
    if let Some(signer) = signer {
        match signing_part(signer.key).ok_or_else(|| Error::invalid("That key can't sign."))? {
            SignPart::Primary(k) => builder.sign(k, signer.password(), HashAlgorithm::Sha256),
            SignPart::Sub(k) => builder.sign(k, signer.password(), HashAlgorithm::Sha256),
        };
    }
    let armored = builder
        .to_armored_string(OsRng, ArmorOptions::default())
        .map_err(|e| auth_or_invalid(e, signer.is_some()))?;

    let b = boundary();
    let mut out = Vec::new();
    let outer: Vec<Field> = fields
        .iter()
        .filter(|f| !f.is_content())
        .map(|f| {
            if hide_subject && f.is("subject") {
                Field::new("Subject", "...")
            } else {
                f.clone()
            }
        })
        .collect();
    write_fields(&mut out, &outer);
    out.extend_from_slice(
        format!(
            "MIME-Version: 1.0\r\n\
             Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=\"{b}\"\r\n\
             \r\n\
             This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)\r\n\
             --{b}\r\n\
             Content-Type: application/pgp-encrypted\r\n\
             Content-Description: PGP/MIME version identification\r\n\
             \r\n\
             Version: 1\r\n\
             \r\n\
             --{b}\r\n\
             Content-Type: application/octet-stream; name=\"encrypted.asc\"\r\n\
             Content-Description: OpenPGP encrypted message\r\n\
             Content-Disposition: inline; filename=\"encrypted.asc\"\r\n\
             \r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(&to_crlf(armored.trim_end().as_bytes()));
    out.extend_from_slice(format!("\r\n\r\n--{b}--\r\n").as_bytes());
    Ok(out)
}

fn auth_or_invalid(e: pgp::errors::Error, signing: bool) -> Error {
    if signing {
        Error::new(
            ErrorCode::Auth,
            format!("Couldn't sign: wrong passphrase? ({e})"),
        )
    } else {
        pgp_error(e)
    }
}

/// Signs a raw message as RFC 3156 multipart/signed (micalg=pgp-sha256):
/// a detached signature over the first part, canonicalized to CRLF.
pub fn sign(raw: &[u8], signer: &Signer<'_>) -> Result<Vec<u8>> {
    let (fields, body) = split(&to_crlf(raw));
    let mut signed = entity(&fields, &body, false);
    // The CRLF before the next delimiter isn't part of what's signed.
    while signed.ends_with(b"\r\n") && !signed.ends_with(b"\r\n\r\n") {
        signed.truncate(signed.len() - 2);
    }
    let pw = signer.password();
    let sig =
        match signing_part(signer.key).ok_or_else(|| Error::invalid("That key can't sign."))? {
            SignPart::Primary(k) => DetachedSignature::sign_binary_data(
                OsRng,
                k,
                &pw,
                HashAlgorithm::Sha256,
                signed.as_slice(),
            ),
            SignPart::Sub(k) => DetachedSignature::sign_binary_data(
                OsRng,
                k,
                &pw,
                HashAlgorithm::Sha256,
                signed.as_slice(),
            ),
        }
        .map_err(|e| auth_or_invalid(e, true))?;
    let armored = sig
        .to_armored_string(ArmorOptions::default())
        .map_err(pgp_error)?;

    let b = boundary();
    let mut out = Vec::new();
    let outer: Vec<Field> = fields.iter().filter(|f| !f.is_content()).cloned().collect();
    write_fields(&mut out, &outer);
    out.extend_from_slice(
        format!(
            "MIME-Version: 1.0\r\n\
             Content-Type: multipart/signed; micalg=pgp-sha256; protocol=\"application/pgp-signature\"; boundary=\"{b}\"\r\n\
             \r\n\
             This is an OpenPGP/MIME signed message (RFC 4880 and 3156)\r\n\
             --{b}\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(&signed);
    out.extend_from_slice(
        format!(
            "\r\n--{b}\r\n\
             Content-Type: application/pgp-signature; name=\"signature.asc\"\r\n\
             Content-Description: OpenPGP digital signature\r\n\
             Content-Disposition: attachment; filename=\"signature.asc\"\r\n\
             \r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(&to_crlf(armored.trim_end().as_bytes()));
    out.extend_from_slice(format!("\r\n\r\n--{b}--\r\n").as_bytes());
    Ok(out)
}

// ---- Reading PGP mail -----------------------------------------------------

/// Whether signatures check out: `Some(true)` when one verifies against a
/// key we hold that carries the sender's address, `Some(false)` when one
/// fails or the key belongs to someone else, `None` when we hold no key
/// that made any of them.
fn judge(
    keys: &[SignedPublicKey],
    sigs: &[&Signature],
    from: Option<&str>,
    check: &dyn Fn(usize, Part<'_>) -> bool,
) -> Option<bool> {
    let mut verdict = None;
    for (index, sig) in sigs.iter().enumerate() {
        for key in keys {
            for part in Part::all(key) {
                if !part.issued(sig) {
                    continue;
                }
                if !check(index, part) {
                    verdict = Some(false);
                } else if from.is_none_or(|f| has_email(key, f)) {
                    return Some(true);
                } else {
                    verdict = Some(false);
                }
            }
        }
    }
    verdict
}

fn sender(fields: &[Field]) -> Option<String> {
    fields
        .iter()
        .find(|f| f.is("from"))
        .and_then(|f| Address::parse_list(&f.value()).into_iter().next())
        .map(|a| a.email)
}

/// Checks a multipart/signed message, or an inline-signed text body.
pub fn verify(raw: &[u8], keyring: &Keyring) -> Security {
    let data = to_crlf(raw);
    let (fields, body) = split(&data);
    let from = sender(&fields);
    let keys = keyring.load().map(|l| l.all_public()).unwrap_or_default();
    let (mime, params) = content_type(&fields);
    if mime == "multipart/signed" {
        let Some(boundary) = param(&params, "boundary") else {
            return Security {
                signed: true,
                ..Security::default()
            };
        };
        let parts = parts(&body, boundary);
        let (Some(signed), Some(signature)) = (parts.first(), parts.get(1)) else {
            return Security {
                signed: true,
                verified: Some(false),
                ..Security::default()
            };
        };
        let (_, sig_body) = split(signature);
        let sig_text = String::from_utf8_lossy(&sig_body);
        let Ok((sig, _)) = DetachedSignature::from_string(sig_text.trim()) else {
            return Security {
                signed: true,
                verified: Some(false),
                ..Security::default()
            };
        };
        let verified = judge(&keys, &[&sig.signature], from.as_deref(), &|_, part| {
            part.verify(&sig.signature, signed)
        });
        return Security {
            encrypted: false,
            signed: true,
            verified,
        };
    }
    if let Some(text) = inline_text(raw)
        && let Some(block) = armored_block(&text, "SIGNED MESSAGE", "SIGNATURE")
    {
        let verified = match CleartextSignedMessage::from_string(block) {
            Ok((msg, _)) => {
                let signed_text = msg.signed_text();
                let sigs: Vec<&Signature> = msg.signatures().iter().collect();
                judge(&keys, &sigs, from.as_deref(), &|i, part| {
                    sigs.get(i)
                        .is_some_and(|s| part.verify(s, signed_text.as_bytes()))
                })
            }
            Err(_) => Some(false),
        };
        return Security {
            encrypted: false,
            signed: true,
            verified,
        };
    }
    Security::default()
}

/// The text of a single-part text/plain message, or of a
/// multipart/alternative's text part, decoded.
fn inline_text(raw: &[u8]) -> Option<String> {
    let message = mail_parser::MessageParser::default().parse(raw)?;
    message.body_text(0).map(|t| t.into_owned())
}

/// `-----BEGIN PGP <begin>-----` through `-----END PGP <end>-----` in `text`.
fn armored_block<'t>(text: &'t str, begin: &str, end: &str) -> Option<&'t str> {
    let start = text.find(&format!("-----BEGIN PGP {begin}-----"))?;
    let end_marker = format!("-----END PGP {end}-----");
    let stop = text[start..].find(&end_marker)? + start + end_marker.len();
    Some(&text[start..stop])
}

/// Decrypts an armored OpenPGP message with our keys: its plaintext, and
/// whether a signature inside checks out (`None` inside when unsigned).
fn open_armored(
    armored: &str,
    loaded: &Loaded,
    passphrase: Passphrase<'_>,
    from: Option<&str>,
) -> Result<(Vec<u8>, Option<Option<bool>>)> {
    let (msg, _) = Message::from_string(armored).map_err(pgp_error)?;
    let Message::Encrypted { esk, .. } = &msg else {
        return Err(Error::invalid("That message isn't encrypted."));
    };
    let candidates: Vec<&SignedSecretKey> = loaded
        .secrets
        .iter()
        .filter(|key| {
            esk.iter().any(|e| match e {
                Esk::PublicKeyEncryptedSessionKey(p) => {
                    p.match_identity(key.primary_key.public_key())
                        || key
                            .secret_subkeys
                            .iter()
                            .any(|s| p.match_identity(s.key.public_key()))
                }
                Esk::SymKeyEncryptedSessionKey(_) => false,
            })
        })
        .collect();
    drop(msg);
    if candidates.is_empty() {
        return Err(Error::new(
            ErrorCode::NotFound,
            "None of your keys can read this message.",
        ));
    }
    let mut last = None;
    for key in candidates {
        let password = if protected(key) {
            match passphrase(&secret_info(key)) {
                Some(p) => Password::from(p),
                None => {
                    last = Some(Error::new(
                        ErrorCode::Auth,
                        "Reading this message needs your key's passphrase.",
                    ));
                    continue;
                }
            }
        } else {
            Password::empty()
        };
        let (msg, _) = Message::from_string(armored).map_err(pgp_error)?;
        let mut msg = match msg.decrypt(&password, key) {
            Ok(msg) => msg,
            Err(e) => {
                last = Some(Error::new(
                    ErrorCode::Auth,
                    format!("Couldn't decrypt: wrong passphrase? ({e})"),
                ));
                continue;
            }
        };
        msg = msg.decompress().map_err(pgp_error)?;
        msg = msg.decompress().map_err(pgp_error)?;
        let data = msg.as_data_vec().map_err(pgp_error)?;
        let verdict = match &msg {
            Message::Signed { reader, .. } => {
                let count = reader.num_signatures().unwrap_or(0);
                let sigs: Vec<&Signature> = (0..count)
                    .filter_map(|i| reader.signature(i).ok().flatten())
                    .collect();
                let keys = loaded.all_public();
                Some(judge(&keys, &sigs, from, &|i, part| {
                    msg.verify_nested_explicit(i, part.as_verifying()).is_ok()
                }))
            }
            _ => None,
        };
        return Ok((data, verdict));
    }
    Err(last.unwrap_or_else(|| Error::new(ErrorCode::Auth, "Couldn't decrypt this message.")))
}

/// Decrypts a PGP/MIME (multipart/encrypted) message, or an inline
/// `-----BEGIN PGP MESSAGE-----` text body, into a raw message
/// [`crate::mime::parse`] reads: the outer headers with the decrypted
/// entity (whose protected headers win). Checks a signature inside the
/// encryption, or an inner multipart/signed.
pub fn decrypt(
    raw: &[u8],
    keyring: &Keyring,
    passphrase: Passphrase<'_>,
) -> Result<(Vec<u8>, Security)> {
    let data = to_crlf(raw);
    let (fields, body) = split(&data);
    let from = sender(&fields);
    let loaded = keyring.load()?;
    let (mime, params) = content_type(&fields);

    if mime == "multipart/encrypted" {
        let boundary = param(&params, "boundary")
            .ok_or_else(|| Error::invalid("A multipart without a boundary."))?;
        let parts = parts(&body, boundary);
        let payload = parts
            .get(1)
            .ok_or_else(|| Error::invalid("The encrypted part is missing."))?;
        let (part_fields, part_body) = split(payload);
        let mut text = String::from_utf8_lossy(&part_body).into_owned();
        if !text.contains("-----BEGIN PGP MESSAGE-----")
            && part_fields.iter().any(|f| {
                f.is("content-transfer-encoding") && f.value().eq_ignore_ascii_case("base64")
            })
        {
            let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(compact) {
                text = String::from_utf8_lossy(&decoded).into_owned();
            }
        }
        let armored = armored_block(&text, "MESSAGE", "MESSAGE")
            .ok_or_else(|| Error::invalid("No OpenPGP message inside."))?;
        let (plain, verdict) = open_armored(armored, &loaded, passphrase, from.as_deref())?;
        let (inner_fields, inner_body) = split(&to_crlf(&plain));
        let mut out = Vec::new();
        let outer: Vec<Field> = fields
            .iter()
            .filter(|f| !f.is_content() && !inner_fields.iter().any(|i| i.is(&f.name)))
            .cloned()
            .collect();
        write_fields(&mut out, &outer);
        out.extend_from_slice(b"MIME-Version: 1.0\r\n");
        let inner_kept: Vec<Field> = inner_fields
            .iter()
            .filter(|f| !f.is("mime-version"))
            .cloned()
            .collect();
        write_fields(&mut out, &inner_kept);
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&inner_body);
        let mut security = Security {
            encrypted: true,
            signed: false,
            verified: None,
        };
        if let Some(verified) = verdict {
            security.signed = true;
            security.verified = verified;
        } else {
            let inner = verify(&out, keyring);
            security.signed = inner.signed;
            security.verified = inner.verified;
        }
        return Ok((out, security));
    }

    if mime == "text/plain" || mime == "multipart/alternative" {
        let text = inline_text(raw).unwrap_or_default();
        if let Some(armored) = armored_block(&text, "MESSAGE", "MESSAGE") {
            let (plain, verdict) = open_armored(armored, &loaded, passphrase, from.as_deref())?;
            let plain = String::from_utf8_lossy(&plain).replace("\r\n", "\n");
            let start = text.find(armored).unwrap_or(0);
            let decrypted = format!(
                "{}{}{}",
                &text[..start],
                plain,
                &text[start + armored.len()..]
            );
            let mut out = Vec::new();
            let outer: Vec<Field> = fields.iter().filter(|f| !f.is_content()).cloned().collect();
            write_fields(&mut out, &outer);
            out.extend_from_slice(
                b"MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n",
            );
            out.extend_from_slice(&to_crlf(decrypted.as_bytes()));
            let security = Security {
                encrypted: true,
                signed: verdict.is_some(),
                verified: verdict.flatten(),
            };
            return Ok((out, security));
        }
    }
    Err(Error::invalid("That message isn't encrypted."))
}

/// Whatever a message needs for reading: decrypted when encrypted (and
/// we can), checked when signed, as it is otherwise. Errors only when an
/// encrypted message couldn't be read; the caller can show the raw one.
pub fn open(
    raw: &[u8],
    keyring: &Keyring,
    passphrase: Passphrase<'_>,
) -> Result<(Vec<u8>, Security)> {
    let (fields, _) = split(&to_crlf(raw));
    let (mime, _) = content_type(&fields);
    let inline_encrypted = || {
        (mime == "text/plain" || mime == "multipart/alternative")
            && inline_text(raw).is_some_and(|t| t.contains("-----BEGIN PGP MESSAGE-----"))
    };
    if mime == "multipart/encrypted" || inline_encrypted() {
        return decrypt(raw, keyring, passphrase);
    }
    Ok((raw.to_vec(), verify(raw, keyring)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(subject: &str, body: &str) -> Vec<u8> {
        mail_builder::MessageBuilder::new()
            .from(("Alice", "alice@example.com"))
            .to(("Bob", "bob@example.org"))
            .subject(subject)
            .message_id("m1@example.com")
            .date(1_796_119_200i64)
            .text_body(body)
            .write_to_vec()
            .unwrap()
    }

    struct Pair {
        _dir: tempfile::TempDir,
        alice: Keyring,
        bob: Keyring,
    }

    /// Alice (no passphrase) and Bob ("hunter2"), each with the other's
    /// public key.
    fn pair() -> Pair {
        let dir = tempfile::tempdir().unwrap();
        let alice = Keyring::at(dir.path().join("alice")).unwrap();
        let bob = Keyring::at(dir.path().join("bob")).unwrap();
        let a = alice
            .generate(Some("Alice"), "alice@example.com", None)
            .unwrap();
        let b = bob
            .generate(Some("Bob"), "Bob@Example.org", Some("hunter2"))
            .unwrap();
        assert!(a.secret && !a.protected && a.can_encrypt && a.can_sign);
        assert!(b.secret && b.protected && b.can_encrypt && b.can_sign);
        assert_eq!(b.emails, vec!["bob@example.org"]);
        bob.import(alice.export_public("alice@example.com").unwrap().as_bytes())
            .unwrap();
        alice
            .import(bob.export_public(&b.fingerprint).unwrap().as_bytes())
            .unwrap();
        Pair {
            _dir: dir,
            alice,
            bob,
        }
    }

    fn bob_pass(_: &KeyInfo) -> Option<String> {
        Some("hunter2".into())
    }

    fn no_pass(_: &KeyInfo) -> Option<String> {
        None
    }

    #[test]
    fn encrypted_and_signed_mail_round_trips() {
        let p = pair();
        let raw = message("Lunch?", "Are you free at noon?");
        let sealed = p
            .alice
            .protect(
                &raw,
                "alice@example.com",
                &["bob@example.org".into()],
                true,
                true,
                &no_pass,
            )
            .unwrap();
        let text = String::from_utf8_lossy(&sealed);
        assert!(text.contains("multipart/encrypted"));
        assert!(text.contains("application/pgp-encrypted"));
        assert!(!text.contains("Are you free"));
        let outer = crate::mime::parse(&sealed).unwrap();
        assert!(outer.security.encrypted);
        assert_eq!(outer.subject, "Lunch?");
        assert_eq!(outer.message_id.as_deref(), Some("m1@example.com"));

        let (plain, security) = decrypt(&sealed, &p.bob, &bob_pass).unwrap();
        assert_eq!(
            security,
            Security {
                encrypted: true,
                signed: true,
                verified: Some(true)
            }
        );
        let parsed = crate::mime::parse(&plain).unwrap();
        assert_eq!(parsed.subject, "Lunch?");
        assert_eq!(parsed.from.email, "alice@example.com");
        assert_eq!(parsed.to[0].email, "bob@example.org");
        assert_eq!(
            parsed.text.as_deref().map(str::trim),
            Some("Are you free at noon?")
        );

        // Sent stays readable to Alice.
        let (mine, _) = open(&sealed, &p.alice, &no_pass).unwrap();
        assert_eq!(crate::mime::parse(&mine).unwrap().subject, "Lunch?");

        // Bob's key needs its passphrase.
        let err = decrypt(&sealed, &p.bob, &no_pass).unwrap_err();
        assert_eq!(err.code, ErrorCode::Auth);
        let wrong = |_: &KeyInfo| Some("nope".to_string());
        assert_eq!(
            decrypt(&sealed, &p.bob, &wrong).unwrap_err().code,
            ErrorCode::Auth
        );
    }

    #[test]
    fn a_hidden_subject_comes_back_from_the_protected_headers() {
        let p = pair();
        let raw = message("Secret plans", "Meet at dawn.");
        let bob_key = p.alice.public_key("bob@example.org").unwrap().unwrap();
        let sealed = encrypt(&raw, &[&bob_key], None, true).unwrap();
        assert_eq!(crate::mime::parse(&sealed).unwrap().subject, "...");
        let (plain, security) = decrypt(&sealed, &p.bob, &bob_pass).unwrap();
        assert_eq!(
            security,
            Security {
                encrypted: true,
                signed: false,
                verified: None
            }
        );
        let parsed = crate::mime::parse(&plain).unwrap();
        assert_eq!(parsed.subject, "Secret plans");
        assert_eq!(parsed.text.as_deref().map(str::trim), Some("Meet at dawn."));
    }

    #[test]
    fn signed_mail_verifies_and_tampering_fails() {
        let p = pair();
        let raw = message("Signed", "Every word of this is mine.\n-- \nAlice");
        let signed = p
            .alice
            .protect(&raw, "alice@example.com", &[], true, false, &no_pass)
            .unwrap();
        let text = String::from_utf8_lossy(&signed).into_owned();
        assert!(text.contains("multipart/signed; micalg=pgp-sha256"));
        assert_eq!(
            verify(&signed, &p.bob),
            Security {
                encrypted: false,
                signed: true,
                verified: Some(true)
            }
        );
        let parsed = crate::mime::parse(&signed).unwrap();
        assert!(parsed.security.signed);
        assert!(parsed.text.unwrap().contains("Every word of this is mine."));
        assert!(parsed.attachments.is_empty());

        // The body changed after signing.
        let tampered = text.replace("Every word", "Not one word");
        assert_eq!(verify(tampered.as_bytes(), &p.bob).verified, Some(false));

        // The signature itself changed.
        let start = text.find("-----BEGIN PGP SIGNATURE-----").unwrap();
        let line = text[start..].find("\r\n\r\n").unwrap() + start + 4;
        let mut bytes = text.into_bytes();
        bytes[line + 10] = if bytes[line + 10] == b'A' { b'B' } else { b'A' };
        assert_ne!(verify(&bytes, &p.bob).verified, Some(true));

        // A keyring without Alice's key can't say.
        let dir = tempfile::tempdir().unwrap();
        let stranger = Keyring::at(dir.path()).unwrap();
        assert_eq!(verify(&signed, &stranger).verified, None);
    }

    #[test]
    fn autocrypt_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let alice = Keyring::at(dir.path().join("alice")).unwrap();
        let bob = Keyring::at(dir.path().join("bob")).unwrap();
        let a = alice
            .generate(Some("Alice"), "alice@example.com", None)
            .unwrap();
        let header = alice.autocrypt_header("alice@example.com", true).unwrap();
        assert!(header.starts_with("addr=alice@example.com; prefer-encrypt=mutual; keydata="));

        let raw = mail_builder::MessageBuilder::new()
            .from(("Alice", "alice@example.com"))
            .to("bob@example.org")
            .subject("Hi")
            .header(
                "Autocrypt",
                mail_builder::headers::raw::Raw::new(header.clone()),
            )
            .text_body("Hello")
            .write_to_vec()
            .unwrap();
        assert!(raw.split(|&b| b == b'\n').all(|line| line.len() <= 160));
        assert_eq!(
            bob.has_keys(&["alice@example.com"]).unwrap(),
            vec![("alice@example.com".into(), false)]
        );
        let learnt = bob.learn_autocrypt(&raw).unwrap().unwrap();
        assert_eq!(learnt.fingerprint, a.fingerprint);
        assert!(!learnt.secret && learnt.can_encrypt);
        assert_eq!(
            bob.has_keys(&["alice@example.com", "carol@example.net"])
                .unwrap(),
            vec![
                ("alice@example.com".into(), true),
                ("carol@example.net".into(), false)
            ]
        );

        // A header for someone other than the sender teaches nothing.
        let forged = String::from_utf8(raw).unwrap().replace(
            "From: \"Alice\" <alice@example.com>",
            "From: mallory@example.net",
        );
        let carol = Keyring::at(dir.path().join("carol")).unwrap();
        assert_eq!(carol.learn_autocrypt(forged.as_bytes()).unwrap(), None);

        // And we can now encrypt to Alice.
        bob.generate(None, "bob@example.org", None).unwrap();
        let sealed = bob
            .protect(
                &message("Re: Hi", "Hello back"),
                "bob@example.org",
                &["alice@example.com".into()],
                false,
                true,
                &no_pass,
            )
            .unwrap();
        let (plain, _) = decrypt(&sealed, &alice, &no_pass).unwrap();
        assert_eq!(
            crate::mime::parse(&plain)
                .unwrap()
                .text
                .as_deref()
                .map(str::trim),
            Some("Hello back")
        );
    }

    #[test]
    fn inline_pgp_decrypts() {
        let p = pair();
        let bob_key = p.alice.public_key("bob@example.org").unwrap().unwrap();
        let mut builder = MessageBuilder::from_bytes("", "Inline secret\r\n".as_bytes().to_vec())
            .seipd_v1(OsRng, SymmetricKeyAlgorithm::AES256);
        match encryption_part(&bob_key).unwrap() {
            Part::Primary(k) => builder.encrypt_to_key(OsRng, k),
            Part::Sub(k) => builder.encrypt_to_key(OsRng, k),
        }
        .unwrap();
        let armored = builder
            .to_armored_string(OsRng, ArmorOptions::default())
            .unwrap();
        let raw = mail_builder::MessageBuilder::new()
            .from(("Alice", "alice@example.com"))
            .to("bob@example.org")
            .subject("Inline")
            .text_body(format!("Before\n\n{armored}\nAfter"))
            .write_to_vec()
            .unwrap();
        assert!(crate::mime::parse(&raw).unwrap().security.encrypted);
        let (plain, security) = open(&raw, &p.bob, &bob_pass).unwrap();
        assert!(security.encrypted && !security.signed);
        let parsed = crate::mime::parse(&plain).unwrap();
        assert_eq!(parsed.subject, "Inline");
        let text = parsed.text.unwrap();
        assert!(text.contains("Inline secret"), "{text}");
        assert!(text.starts_with("Before") && text.trim_end().ends_with("After"));
    }

    #[test]
    fn keys_list_and_remove() {
        let p = pair();
        let keys = p.alice.list().unwrap();
        assert_eq!(keys.len(), 2);
        assert!(keys[0].secret && keys[0].emails == ["alice@example.com"]);
        assert!(!keys[1].secret && keys[1].emails == ["bob@example.org"]);
        p.alice.remove(&keys[1].fingerprint).unwrap();
        assert_eq!(p.alice.list().unwrap().len(), 1);
        assert!(p.alice.public_key("bob@example.org").unwrap().is_none());
        assert!(p.alice.import(b"not a key").is_err());
    }
}
