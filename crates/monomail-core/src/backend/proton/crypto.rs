//! Proton's keys and messages: unlocking the account's keys with Proton's
//! own crates, decrypting what the API sends, and encrypting what goes out.

use crate::{Error, ErrorCode, Result};
use proton_crypto_account::keys::{
    AddressKeys, LockedKey, UnlockedAddressKey, UnlockedAddressKeys, UnlockedUserKeys, UserKeys,
};
use proton_crypto_account::proton_crypto::crypto::{
    DataEncoding, Decryptor, DecryptorSync, Encryptor, EncryptorSync, PGPMessage, PGPProviderSync,
    SessionKeyAlgorithm, Signer, SignerSync, VerifiedData,
};
use proton_crypto_account::salts::{KeySecret, Salt, Salts};
use serde::Deserialize;

/// One of the account's addresses, as `/core/v4/addresses` lists it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ApiAddress {
    #[serde(rename = "ID")]
    pub id: String,
    pub email: String,
    #[serde(default)]
    pub display_name: String,
    /// 1 when mail can go out from it.
    #[serde(default)]
    pub send: u8,
    /// 1 when it's enabled.
    #[serde(default)]
    pub status: u8,
    #[serde(default)]
    pub order: i64,
    #[serde(default)]
    pub keys: Vec<LockedKey>,
}

/// An address with its keys unlocked.
pub struct Address<P: PGPProviderSync> {
    pub id: String,
    pub email: String,
    pub name: String,
    pub can_send: bool,
    keys: UnlockedAddressKeys<P>,
}

impl<P: PGPProviderSync> Address<P> {
    fn primary(&self) -> Result<&UnlockedAddressKey<P>> {
        self.keys
            .iter()
            .find(|k| k.primary)
            .or_else(|| self.keys.first())
            .ok_or_else(|| locked(&self.email))
    }
}

fn locked(email: &str) -> Error {
    Error::new(
        ErrorCode::Auth,
        format!("Monomail couldn't unlock the keys of {email}."),
    )
}

fn crypto(what: &str) -> impl Fn(proton_crypto_account::proton_crypto::CryptoError) -> Error + '_ {
    move |e| Error::new(ErrorCode::Server, format!("Couldn't {what}: {e}"))
}

/// The passphrase the user's keys unlock with: the mailbox password, hashed
/// with the primary key's salt.
pub fn key_passphrase(
    salts: Vec<Salt>,
    user_keys: &[LockedKey],
    mailbox_password: &str,
) -> Result<KeySecret> {
    let key = user_keys
        .iter()
        .find(|k| k.primary)
        .or_else(|| user_keys.first())
        .ok_or_else(|| Error::new(ErrorCode::Server, "Proton sent no keys for the account."))?;
    let srp = proton_crypto_account::proton_crypto::ProtonSRP::new_sync();
    Salts::new(salts)
        .salt_for_key(&srp, &key.id, mailbox_password.as_bytes())
        .map_err(|e| {
            Error::new(
                ErrorCode::Server,
                format!("Couldn't use the key's salt: {e}"),
            )
        })
}

/// The account's unlocked keys.
pub struct Keyring<P: PGPProviderSync> {
    pgp: P,
    pub addresses: Vec<Address<P>>,
}

impl<P: PGPProviderSync> Keyring<P> {
    /// Unlocks the user's keys with `passphrase`, then each address's keys
    /// with those.
    pub fn unlock(
        pgp: P,
        user_keys: Vec<LockedKey>,
        addresses: Vec<ApiAddress>,
        passphrase: &KeySecret,
    ) -> Result<Keyring<P>> {
        let unlocked = UserKeys::new(user_keys).unlock(&pgp, passphrase);
        if unlocked.unlocked_keys.is_empty() {
            return Err(Error::new(
                ErrorCode::Auth,
                "Monomail couldn't unlock the account's keys: the mailbox password looks wrong.",
            ));
        }
        let user: UnlockedUserKeys<P> = unlocked.unlocked_keys.into();
        let mut out = Vec::new();
        let mut addresses = addresses;
        addresses.sort_by_key(|a| a.order);
        for address in addresses {
            let result = AddressKeys::new(address.keys.clone()).unlock(
                &pgp,
                user.as_slice(),
                Some(passphrase),
            );
            if result.unlocked_keys.is_empty() {
                continue;
            }
            out.push(Address {
                id: address.id,
                name: address.display_name,
                can_send: address.send == 1 && address.status == 1,
                email: address.email,
                keys: UnlockedAddressKeys(result.unlocked_keys),
            });
        }
        if out.is_empty() {
            return Err(Error::new(
                ErrorCode::Auth,
                "Monomail couldn't unlock any of the account's address keys.",
            ));
        }
        Ok(Keyring {
            pgp,
            addresses: out,
        })
    }

    pub fn address(&self, id: &str) -> Option<&Address<P>> {
        self.addresses.iter().find(|a| a.id == id)
    }

    /// The address that sends as `email`, or the first that can send.
    pub fn sender(&self, email: &str) -> Result<&Address<P>> {
        self.addresses
            .iter()
            .find(|a| a.can_send && a.email.eq_ignore_ascii_case(email))
            .or_else(|| self.addresses.iter().find(|a| a.can_send))
            .ok_or_else(|| Error::invalid("None of the account's addresses can send."))
    }

    /// The keys that may open a message for `address`: its own, then the rest.
    fn decryption_keys(&self, address: &str) -> Vec<&UnlockedAddressKey<P>> {
        let mut keys: Vec<&UnlockedAddressKey<P>> = self
            .address(address)
            .map(|a| a.keys.iter().collect())
            .unwrap_or_default();
        for other in self.addresses.iter().filter(|a| a.id != address) {
            keys.extend(other.keys.iter());
        }
        keys
    }

    /// Opens an armored message body.
    pub fn decrypt_body(&self, address: &str, armored: &str) -> Result<Vec<u8>> {
        let keys = self.decryption_keys(address);
        let keys: Vec<&P::PrivateKey> = keys.iter().map(|k| &k.private_key).collect();
        self.pgp
            .new_decryptor()
            .with_decryption_key_refs(&keys)
            .decrypt(armored.as_bytes(), DataEncoding::Armor)
            .map(VerifiedData::into_vec)
            .map_err(crypto("decrypt the message"))
    }

    /// Opens an attachment from its key packets and its data.
    pub fn decrypt_attachment(
        &self,
        address: &str,
        key_packets: &[u8],
        data: &[u8],
    ) -> Result<Vec<u8>> {
        let keys = self.decryption_keys(address);
        let keys: Vec<&P::PrivateKey> = keys.iter().map(|k| &k.private_key).collect();
        let mut message = key_packets.to_vec();
        message.extend_from_slice(data);
        self.pgp
            .new_decryptor()
            .with_decryption_key_refs(&keys)
            .decrypt(&message, DataEncoding::Bytes)
            .map(VerifiedData::into_vec)
            .map_err(crypto("decrypt an attachment"))
    }

    /// `data` encrypted to the address's own key and signed by it, armored,
    /// as a draft's body is kept.
    pub fn encrypt_armored(&self, address: &Address<P>, data: &[u8]) -> Result<String> {
        let key = address.primary()?;
        let message = self
            .pgp
            .new_encryptor()
            .with_encryption_key(&key.public_key)
            .with_signing_key(&key.private_key)
            .encrypt(data)
            .map_err(crypto("encrypt the message"))?;
        let armored = message.armor().map_err(crypto("armor the message"))?;
        String::from_utf8(armored).map_err(|e| Error::new(ErrorCode::Server, e.to_string()))
    }

    /// `data` encrypted to the address's own key, split into its key packets
    /// and data packet, with the session key that opens the data.
    pub fn encrypt_split(&self, address: &Address<P>, data: &[u8], sign: bool) -> Result<Split> {
        let key = address.primary()?;
        let mut encryptor = self
            .pgp
            .new_encryptor()
            .with_encryption_key(&key.public_key);
        if sign {
            encryptor = encryptor.with_signing_key(&key.private_key);
        }
        let message = encryptor
            .encrypt(data)
            .map_err(crypto("encrypt the message"))?;
        let key_packets = message.as_key_packets().to_vec();
        let session = self
            .pgp
            .new_decryptor()
            .with_decryption_key(&key.private_key)
            .decrypt_session_key(&key_packets)
            .map_err(crypto("read back the session key"))?;
        let (bytes, algorithm) = self
            .pgp
            .session_key_export(&session)
            .map_err(crypto("export the session key"))?;
        Ok(Split {
            key_packets,
            data_packet: message.as_data_packet().to_vec(),
            session_key: bytes.as_ref().to_vec(),
            algorithm: match algorithm {
                SessionKeyAlgorithm::Aes128 => "aes128",
                _ => "aes256",
            },
        })
    }

    /// A detached binary signature over `data` by the address's key.
    pub fn sign(&self, address: &Address<P>, data: &[u8]) -> Result<Vec<u8>> {
        let key = address.primary()?;
        self.pgp
            .new_signer()
            .with_signing_key(&key.private_key)
            .sign_detached(data, DataEncoding::Bytes)
            .map_err(crypto("sign the attachment"))
    }

    /// A session key encrypted to a recipient's armored public key.
    pub fn wrap_session_key(&self, split: &Split, public_key: &str) -> Result<Vec<u8>> {
        let algorithm = if split.algorithm == "aes128" {
            SessionKeyAlgorithm::Aes128
        } else {
            SessionKeyAlgorithm::Aes256
        };
        let session = self
            .pgp
            .session_key_import(&split.session_key, algorithm)
            .map_err(crypto("import the session key"))?;
        let key = self
            .pgp
            .public_key_import(public_key.as_bytes(), DataEncoding::Armor)
            .map_err(crypto("read the recipient's key"))?;
        self.pgp
            .new_encryptor()
            .with_encryption_key(&key)
            .encrypt_session_key(&session)
            .map_err(crypto("encrypt to the recipient"))
    }
}

/// An encrypted message split as Proton's send API takes it.
pub struct Split {
    pub key_packets: Vec<u8>,
    pub data_packet: Vec<u8>,
    pub session_key: Vec<u8>,
    pub algorithm: &'static str,
}

impl std::fmt::Debug for Split {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Split([hidden])")
    }
}
