// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Sealed messages between paired instances (this app, a phone, ...), for
//! store-and-forward transports such as drop folders in an S3 bucket, where
//! the transport is untrusted and the two sides are rarely online together.
//!
//! **Receiving keys.** Each instance has a receiving key for X-Wing, the
//! hybrid X25519 + ML-KEM-768 KEM (draft-connolly-cfrg-xwing-kem). Its
//! public half is published as a [`KemCert`] signed by the instance key, so
//! a peer that pinned the instance key can trust it. Receiving keys rotate
//! every [`ROTATE_AFTER`]; old ones are kept for [`KEEP_FOR`] to open
//! late messages, then deleted. That bounds what a stolen receiving key can
//! read to recent messages that were not deleted after reading.
//!
//! **Messages.** [`seal`] encapsulates to the recipient's current receiving
//! key, derives a one-time key with HKDF-SHA256 from the shared secret and
//! the header, encrypts with ChaCha20-Poly1305 (the header as associated
//! data), and signs the whole message with the sender's instance key (both
//! Ed25519 and ML-DSA-65 halves). [`open`] checks the signature against the
//! sender's pinned key first, then decrypts.
//!
//! Wire format (strings are a 4-byte big-endian length and the bytes):
//! ```text
//! string "ghvisualize-sealed-v1"
//! string sender fingerprint     (32 bytes, SHA-256 of the instance key blob)
//! string recipient key id       (16 bytes, see KemCert::key_id)
//! u64    sent at                (Unix seconds)
//! string message id             (16 random bytes)
//! string X-Wing ciphertext      (1120 bytes)
//! string ChaCha20-Poly1305 ciphertext and tag
//! string signature              (over everything above)
//! ```
//! Replay protection (remembering message ids) and ordering belong to the
//! transport, which sees every message it accepts.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x_wing::{Decapsulator, Encapsulate, KeyExport, TryDecapsulate};
use zeroize::Zeroizing;

use crate::instance_key::{
    InstanceKey, PublicKey, check_private, create_dir_private, put_string, take_string,
    write_private,
};

const MESSAGE_LABEL: &str = "ghvisualize-sealed-v1";
const CERT_LABEL: &str = "ghvisualize-kem-cert-v1";
const PRIVATE_HEADER: &str = "ghvisualize-kem-key-v1";

/// A new receiving key is made when the newest is this old (7 days).
pub const ROTATE_AFTER: u64 = 7 * 24 * 3600;
/// Receiving keys are kept this long (30 days), then deleted. Peers must not
/// use a certificate past its `expires` (created + ROTATE_AFTER + 7 days),
/// so messages to it arrive well before the key is gone.
pub const KEEP_FOR: u64 = 30 * 24 * 3600;
const VALID_FOR: u64 = ROTATE_AFTER + 7 * 24 * 3600;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A receiving key's public half, signed by its owner's instance key.
#[derive(Clone, Debug, PartialEq)]
pub struct KemCert {
    pub public: Vec<u8>, // X-Wing encapsulation key, 1216 bytes
    pub created: u64,
    pub expires: u64,
    signature: Vec<u8>,
}

impl KemCert {
    fn body(public: &[u8], created: u64, expires: u64) -> Vec<u8> {
        let mut out = Vec::new();
        put_string(&mut out, CERT_LABEL.as_bytes());
        put_string(&mut out, public);
        out.extend_from_slice(&created.to_be_bytes());
        out.extend_from_slice(&expires.to_be_bytes());
        out
    }

    /// The first 16 bytes of the SHA-256 of the public key.
    pub fn key_id(&self) -> [u8; 16] {
        key_id(&self.public)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Self::body(&self.public, self.created, self.expires);
        put_string(&mut out, &self.signature);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let mut rest = bytes;
        if take_string(&mut rest)? != CERT_LABEL.as_bytes() {
            bail!("not a receiving key certificate");
        }
        let public = take_string(&mut rest)?.to_vec();
        let created = take_u64(&mut rest)?;
        let expires = take_u64(&mut rest)?;
        let signature = take_string(&mut rest)?.to_vec();
        if !rest.is_empty() {
            bail!("trailing bytes after the certificate");
        }
        Ok(Self {
            public,
            created,
            expires,
            signature,
        })
    }

    /// Check the certificate against its owner's pinned instance key and the
    /// time; the key to seal messages to.
    pub fn verify(&self, owner: &PublicKey, now: u64) -> Result<x_wing::EncapsulationKey> {
        let body = Self::body(&self.public, self.created, self.expires);
        if !owner.verify(&body, &self.signature) {
            bail!("the receiving key is not signed by this instance");
        }
        if now >= self.expires {
            bail!("the receiving key expired; fetch the peer's current one");
        }
        if self.created > now + 600 {
            bail!("the receiving key claims to be created in the future");
        }
        x_wing::EncapsulationKey::try_from(self.public.as_slice())
            .map_err(|_| anyhow::anyhow!("invalid X-Wing key"))
    }
}

fn key_id(public: &[u8]) -> [u8; 16] {
    let d = Sha256::digest(public);
    d[..16].try_into().expect("16 of 32 bytes")
}

struct ReceivingKey {
    secret: x_wing::DecapsulationKeyRejectNonContrib,
    cert: KemCert,
}

/// This instance's receiving keys, newest first.
pub struct ReceivingKeys {
    keys: Vec<ReceivingKey>,
}

/// Where the receiving keys are kept: `<instance dir>/kem`.
pub fn kem_dir() -> Option<PathBuf> {
    crate::instance_key::key_dir().map(|d| d.join("kem"))
}

impl ReceivingKeys {
    pub fn load_or_rotate(instance: &InstanceKey) -> Result<Self> {
        let dir = kem_dir().context("no data directory for receiving keys")?;
        Self::load_or_rotate_in(&dir, instance, now())
    }

    /// Load the receiving keys in `dir`; make a new one if the newest is due
    /// for rotation (or there is none); delete those past [`KEEP_FOR`].
    pub fn load_or_rotate_in(dir: &Path, instance: &InstanceKey, now: u64) -> Result<Self> {
        create_dir_private(dir)?;
        // The app and ghvisualize-agent may both find a rotation due: under
        // the lock only one makes the new key, and the other loads it.
        crate::agent::with_lock(&dir.join("rotate"), || {
            Self::load_or_rotate_locked(dir, instance, now)
        })
    }

    fn load_or_rotate_locked(dir: &Path, instance: &InstanceKey, now: u64) -> Result<Self> {
        let mut keys = Vec::new();
        for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("key") {
                continue;
            }
            let key = load_key(&path, instance)?;
            if now.saturating_sub(key.cert.created) > KEEP_FOR {
                fs::remove_file(&path)
                    .with_context(|| format!("deleting the old key {}", path.display()))?;
                continue;
            }
            keys.push(key);
        }
        keys.sort_by(|a, b| b.cert.created.cmp(&a.cert.created));
        let due = keys
            .first()
            .is_none_or(|k| now.saturating_sub(k.cert.created) >= ROTATE_AFTER);
        if due {
            keys.insert(0, create_key(dir, instance, now)?);
        }
        Ok(Self { keys })
    }

    /// The certificate peers should seal to now.
    pub fn current(&self) -> &KemCert {
        &self.keys[0].cert
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    fn find(&self, id: &[u8]) -> Option<&ReceivingKey> {
        self.keys.iter().find(|k| k.cert.key_id() == id)
    }
}

fn create_key(dir: &Path, instance: &InstanceKey, now: u64) -> Result<ReceivingKey> {
    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut seed[..]).context("no randomness for a receiving key")?;
    let secret = x_wing::DecapsulationKeyRejectNonContrib::from(*seed);
    let public = secret.encapsulation_key().to_bytes().to_vec();
    let expires = now + VALID_FOR;
    let signature = instance.sign(&KemCert::body(&public, now, expires));
    let cert = KemCert {
        public,
        created: now,
        expires,
        signature,
    };
    let text = Zeroizing::new(format!(
        "{PRIVATE_HEADER}\nseed {}\ncert {}\n",
        STANDARD.encode(&seed[..]),
        STANDARD.encode(cert.to_bytes()),
    ));
    // Named by creation time and key id: unique, and sorted by age.
    let path = dir.join(format!("{now}-{}.key", hex(&cert.key_id()[..4])));
    write_private(&path, text.as_bytes())?;
    Ok(ReceivingKey { secret, cert })
}

fn load_key(path: &Path, instance: &InstanceKey) -> Result<ReceivingKey> {
    check_private(path)?;
    let text = Zeroizing::new(
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    );
    let mut lines = text.lines();
    if lines.next() != Some(PRIVATE_HEADER) {
        bail!("{} is not a receiving key", path.display());
    }
    let (mut seed, mut cert) = (None, None);
    for line in lines {
        match line.split_once(' ') {
            Some(("seed", v)) => seed = Some(Zeroizing::new(STANDARD.decode(v.trim())?)),
            Some(("cert", v)) => cert = Some(KemCert::from_bytes(&STANDARD.decode(v.trim())?)?),
            _ => {}
        }
    }
    let (Some(seed), Some(cert)) = (seed, cert) else {
        bail!("{} is incomplete", path.display());
    };
    let seed: [u8; 32] = seed
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("the seed in {} is not 32 bytes", path.display()))?;
    let secret = x_wing::DecapsulationKeyRejectNonContrib::from(seed);
    // The file must describe itself: its certificate is ours and matches.
    let body = KemCert::body(&cert.public, cert.created, cert.expires);
    if secret.encapsulation_key().to_bytes().as_slice() != cert.public.as_slice()
        || !instance.public().verify(&body, &cert.signature)
    {
        bail!("{} does not belong to this instance key", path.display());
    }
    Ok(ReceivingKey { secret, cert })
}

/// An opened message.
#[derive(Debug, PartialEq)]
pub struct Opened {
    pub plaintext: Vec<u8>,
    pub message_id: [u8; 16],
    pub sent_at: u64,
}

struct Header<'a> {
    sender: &'a [u8],
    key_id: &'a [u8],
    sent_at: u64,
    message_id: &'a [u8],
}

impl Header<'_> {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_string(&mut out, MESSAGE_LABEL.as_bytes());
        put_string(&mut out, self.sender);
        put_string(&mut out, self.key_id);
        out.extend_from_slice(&self.sent_at.to_be_bytes());
        put_string(&mut out, self.message_id);
        out
    }
}

fn message_key(shared: &[u8], header: &[u8], kem_ct: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut info = header.to_vec();
    info.extend_from_slice(&Sha256::digest(kem_ct));
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(MESSAGE_LABEL.as_bytes()), shared)
        .expand(&info, &mut key[..])
        .expect("32 bytes is a valid HKDF-SHA256 length");
    key
}

/// Seal `plaintext` from `sender` to the owner of `recipient` (a certificate
/// already checked with [`KemCert::verify`] by the caller, who passes the
/// key it returned).
pub fn seal(
    sender: &InstanceKey,
    recipient_cert: &KemCert,
    recipient_key: &x_wing::EncapsulationKey,
    plaintext: &[u8],
    sent_at: u64,
) -> Result<Vec<u8>> {
    let mut message_id = [0u8; 16];
    getrandom::fill(&mut message_id).context("no randomness for a message id")?;
    let sender_fp = sender.public().fingerprint_bytes();
    let key_id = recipient_cert.key_id();
    let header = Header {
        sender: &sender_fp,
        key_id: &key_id,
        sent_at,
        message_id: &message_id,
    }
    .encode();

    let (kem_ct, shared) = recipient_key.encapsulate();
    let key = message_key(shared.as_slice(), &header, kem_ct.as_slice());
    // The key is used once, so a zero nonce is safe.
    let sealed = ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt(
            &Nonce::default(),
            Payload {
                msg: plaintext,
                aad: &header,
            },
        )
        .map_err(|_| anyhow::anyhow!("encryption failed"))?;

    let mut out = header;
    put_string(&mut out, kem_ct.as_slice());
    put_string(&mut out, &sealed);
    let signature = sender.sign(&out);
    put_string(&mut out, &signature);
    Ok(out)
}

/// Open a message from `sender` (the peer's pinned instance key) with this
/// instance's receiving keys. Fails, without decrypting anything, unless the
/// sender's signature holds.
pub fn open(keys: &ReceivingKeys, sender: &PublicKey, message: &[u8]) -> Result<Opened> {
    let mut rest = message;
    if take_string(&mut rest)? != MESSAGE_LABEL.as_bytes() {
        bail!("not a sealed ghvisualize message");
    }
    let sender_fp = take_string(&mut rest)?;
    let key_id = take_string(&mut rest)?;
    let sent_at = take_u64(&mut rest)?;
    let message_id = take_string(&mut rest)?;
    let kem_ct = take_string(&mut rest)?;
    let sealed = take_string(&mut rest)?;
    let signed_len = message.len() - rest.len();
    let signature = take_string(&mut rest)?;
    if !rest.is_empty() {
        bail!("trailing bytes after the message");
    }
    if sender_fp != sender.fingerprint_bytes() {
        bail!("the message is from another instance");
    }
    if !sender.verify(&message[..signed_len], signature) {
        bail!("the sender's signature does not verify");
    }
    let Some(key) = keys.find(key_id) else {
        bail!("the message is for a receiving key this instance no longer has");
    };
    let message_id: [u8; 16] = message_id
        .try_into()
        .map_err(|_| anyhow::anyhow!("the message id is not 16 bytes"))?;
    let header = Header {
        sender: sender_fp,
        key_id,
        sent_at,
        message_id: &message_id,
    }
    .encode();
    let ct = x_wing::Ciphertext::try_from(kem_ct)
        .map_err(|_| anyhow::anyhow!("the KEM ciphertext has the wrong length"))?;
    let shared = key
        .secret
        .try_decapsulate(&ct)
        .map_err(|_| anyhow::anyhow!("the KEM ciphertext is invalid"))?;
    let msg_key = message_key(shared.as_slice(), &header, kem_ct);
    let plaintext = ChaCha20Poly1305::new(&Key::from(*msg_key))
        .decrypt(
            &Nonce::default(),
            Payload {
                msg: sealed,
                aad: &header,
            },
        )
        .map_err(|_| anyhow::anyhow!("the message does not decrypt"))?;
    Ok(Opened {
        plaintext,
        message_id,
        sent_at,
    })
}

fn take_u64(rest: &mut &[u8]) -> Result<u64> {
    if rest.len() < 8 {
        bail!("truncated data");
    }
    let v = u64::from_be_bytes(rest[..8].try_into()?);
    *rest = &rest[8..];
    Ok(v)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ghvisualize-sealed-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    struct Peer {
        dir: PathBuf,
        instance: InstanceKey,
        keys: ReceivingKeys,
    }

    fn peer(name: &str, now: u64) -> Peer {
        let dir = scratch(name);
        let instance = InstanceKey::load_or_create_in(&dir).unwrap();
        let keys = ReceivingKeys::load_or_rotate_in(&dir.join("kem"), &instance, now).unwrap();
        Peer {
            dir,
            instance,
            keys,
        }
    }

    const T: u64 = 1_800_000_000;

    #[test]
    fn a_message_round_trips_and_binds_everything() {
        let desktop = peer("desktop", T);
        let phone = peer("phone", T);
        let cert = KemCert::from_bytes(&phone.keys.current().to_bytes()).unwrap();
        let ek = cert.verify(phone.instance.public(), T).unwrap();
        let msg = seal(&desktop.instance, &cert, &ek, b"hello phone", T).unwrap();

        let opened = open(&phone.keys, desktop.instance.public(), &msg).unwrap();
        assert_eq!(opened.plaintext, b"hello phone");
        assert_eq!(opened.sent_at, T);

        // Every byte matters: flipping any one makes it fail.
        for i in (0..msg.len()).step_by(97) {
            let mut bad = msg.clone();
            bad[i] ^= 0x20;
            assert!(
                open(&phone.keys, desktop.instance.public(), &bad).is_err(),
                "byte {i}"
            );
        }
        // Not from the claimed sender; not for another recipient.
        assert!(open(&phone.keys, phone.instance.public(), &msg).is_err());
        assert!(open(&desktop.keys, desktop.instance.public(), &msg).is_err());
        // Two seals of the same text differ (fresh KEM randomness and id).
        let again = seal(&desktop.instance, &cert, &ek, b"hello phone", T).unwrap();
        assert_ne!(again, msg);
        let _ = fs::remove_dir_all(&desktop.dir);
        let _ = fs::remove_dir_all(&phone.dir);
    }

    #[test]
    fn certificates_are_checked() {
        let phone = peer("cert-phone", T);
        let other = peer("cert-other", T);
        let cert = phone.keys.current().clone();
        assert!(cert.verify(phone.instance.public(), T).is_ok());
        assert!(cert.verify(other.instance.public(), T).is_err()); // wrong owner
        assert!(cert.verify(phone.instance.public(), cert.expires).is_err()); // expired
        let mut forged = cert.clone();
        forged.expires += 3600;
        assert!(forged.verify(phone.instance.public(), T).is_err());
        let _ = fs::remove_dir_all(&phone.dir);
        let _ = fs::remove_dir_all(&other.dir);
    }

    #[test]
    fn receiving_keys_rotate_and_old_ones_still_open() {
        let desktop = peer("rot-desktop", T);
        let phone = peer("rot-phone", T);
        let kem = phone.dir.join("kem");
        let first = phone.keys.current().clone();
        let ek = first.verify(phone.instance.public(), T).unwrap();
        let early = seal(&desktop.instance, &first, &ek, b"sent before rotation", T).unwrap();

        // Reloading before rotation is due keeps the same key.
        let same = ReceivingKeys::load_or_rotate_in(&kem, &phone.instance, T + 3600).unwrap();
        assert_eq!(same.current(), &first);
        assert_eq!(same.len(), 1);

        // After ROTATE_AFTER a new key is current; the old one still opens.
        let later = T + ROTATE_AFTER;
        let rotated = ReceivingKeys::load_or_rotate_in(&kem, &phone.instance, later).unwrap();
        assert_ne!(rotated.current(), &first);
        assert_eq!(rotated.len(), 2);
        let opened = open(&rotated, desktop.instance.public(), &early).unwrap();
        assert_eq!(opened.plaintext, b"sent before rotation");

        // Past KEEP_FOR the old key is deleted, and its messages no longer open.
        let much_later = T + KEEP_FOR + 1;
        let pruned = ReceivingKeys::load_or_rotate_in(&kem, &phone.instance, much_later).unwrap();
        assert!(pruned.keys.iter().all(|k| k.cert != first));
        let err = open(&pruned, desktop.instance.public(), &early).unwrap_err();
        assert!(err.to_string().contains("no longer has"), "{err}");
        let _ = fs::remove_dir_all(&desktop.dir);
        let _ = fs::remove_dir_all(&phone.dir);
    }

    #[test]
    fn a_key_file_from_another_instance_is_refused() {
        let a = peer("swap-a", T);
        let b = peer("swap-b", T);
        // Copy b's receiving key into a's folder.
        let b_key = fs::read_dir(b.dir.join("kem"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::copy(&b_key, a.dir.join("kem").join(b_key.file_name().unwrap())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = a.dir.join("kem").join(b_key.file_name().unwrap());
            fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let err = ReceivingKeys::load_or_rotate_in(&a.dir.join("kem"), &a.instance, T)
            .err()
            .unwrap();
        assert!(err.to_string().contains("does not belong"), "{err}");
        let _ = fs::remove_dir_all(&a.dir);
        let _ = fs::remove_dir_all(&b.dir);
    }
}
