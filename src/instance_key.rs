// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! The instance key: a long-lived signing key identifying this ghvisualize
//! (one per user and machine), like an SSH host key. Other apps pin its
//! fingerprint on first contact; later connections prove they talk to the
//! same instance by checking a signature, made over a fresh key exchange,
//! against it. The key only signs; confidentiality comes from the
//! per-connection exchange, so a stolen key cannot decrypt past traffic.
//!
//! It is a hybrid of Ed25519 and ML-DSA-65 (FIPS 204, post-quantum): a
//! signature is valid only if both halves verify, so it stays safe while
//! either algorithm does.
//!
//! Files, in `<data dir>/instance/` (mode 0700):
//! - `instance_key` (mode 0600): the two 32-byte seeds both keys derive from.
//! - `instance_key.pub`: `<algorithm> <base64 public key blob> <comment>`.
//!
//! The public key blob, like SSH's wire format, is a sequence of strings,
//! each a 4-byte big-endian length and the bytes: the algorithm name, the
//! Ed25519 public key (32 bytes) and the ML-DSA-65 public key (1952 bytes).
//! The fingerprint is `SHA256:` and the unpadded base64 of its SHA-256.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use ed25519_dalek::Signer as _;
use ml_dsa::MlDsa65;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// The algorithm's name, in the public key file and the key blob.
pub const ALGORITHM: &str = "ghvisualize-ed25519-mldsa65";
/// Separates instance-key signatures from any other use of the same keys.
const CONTEXT: &[u8] = b"ghvisualize-instance-key-v1";
const PRIVATE_HEADER: &str = "ghvisualize-instance-key-v1";

/// The instance's key pair.
pub struct InstanceKey {
    ed25519: ed25519_dalek::SigningKey,
    mldsa: ml_dsa::SigningKey<MlDsa65>,
    public: PublicKey,
}

/// An instance's public key, as another app would pin it.
#[derive(Clone, PartialEq)]
pub struct PublicKey {
    ed25519: ed25519_dalek::VerifyingKey,
    mldsa: ml_dsa::VerifyingKey<MlDsa65>,
}

impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PublicKey({})", self.fingerprint())
    }
}

/// The instance key's directory.
pub fn key_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("GHVISUALIZE_INSTANCE_DIR") {
        return Some(PathBuf::from(d));
    }
    crate::agent::data_dir().map(|d| d.join("instance"))
}

impl InstanceKey {
    /// Load the instance key, creating it on first use.
    pub fn load_or_create() -> Result<Self> {
        let dir = key_dir().context("no data directory for the instance key")?;
        Self::load_or_create_in(&dir)
    }

    pub fn load_or_create_in(dir: &Path) -> Result<Self> {
        let path = dir.join("instance_key");
        if !path.exists() {
            create_dir_private(dir)?;
            let mut seeds = Zeroizing::new([0u8; 64]);
            getrandom::fill(&mut seeds[..]).context("no randomness for the instance key")?;
            let key = Self::from_seeds(&seeds[..32].try_into()?, &seeds[32..].try_into()?);
            // Two processes (the app and ghvisualize-agent) may start at once:
            // write a temporary file, then link it into place, which fails if
            // the other got there first. Then use whichever key won.
            // The temporary name is unique per call, not just per process:
            // threads of one process may race here too.
            static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = dir.join(format!(".instance_key.{}.{seq}.tmp", std::process::id()));
            write_private(&tmp, key.private_text().as_bytes())?;
            let linked = fs::hard_link(&tmp, &path);
            let _ = fs::remove_file(&tmp);
            match linked {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("saving {}", path.display()));
                }
            }
        }
        let key = Self::load(&path)?;
        // The public file is derived; (re)write it if missing or different.
        let pub_path = dir.join("instance_key.pub");
        let pub_text = key.public.to_line(&comment());
        let current = fs::read_to_string(&pub_path).unwrap_or_default();
        if PublicKey::parse_line(&current).ok().as_ref() != Some(&key.public) {
            crate::agent::write_atomic(&pub_path, pub_text.as_bytes())?;
        }
        Ok(key)
    }

    /// Read a private key file.
    pub fn load(path: &Path) -> Result<Self> {
        check_private(path)?;
        let text = Zeroizing::new(
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
        );
        let mut lines = text.lines();
        if lines.next() != Some(PRIVATE_HEADER) {
            bail!("{} is not a ghvisualize instance key", path.display());
        }
        let mut ed = None;
        let mut ml = None;
        for line in lines {
            let (name, value) = line.split_once(' ').unwrap_or((line, ""));
            let slot = match name {
                "ed25519-seed" => &mut ed,
                "ml-dsa-65-seed" => &mut ml,
                _ => continue,
            };
            let bytes = Zeroizing::new(
                STANDARD
                    .decode(value.trim())
                    .with_context(|| format!("{name} in {}", path.display()))?,
            );
            let seed: [u8; 32] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("{name} in {} is not 32 bytes", path.display()))?;
            *slot = Some(Zeroizing::new(seed));
        }
        match (ed, ml) {
            (Some(ed), Some(ml)) => Ok(Self::from_seeds(&ed, &ml)),
            _ => bail!("{} is missing a seed", path.display()),
        }
    }

    fn from_seeds(ed: &[u8; 32], ml: &[u8; 32]) -> Self {
        let ed25519 = ed25519_dalek::SigningKey::from_bytes(ed);
        let mldsa = ml_dsa::SigningKey::<MlDsa65>::from_seed(&(*ml).into());
        let public = PublicKey {
            ed25519: ed25519.verifying_key(),
            mldsa: ml_dsa::signature::Keypair::verifying_key(&mldsa),
        };
        Self {
            ed25519,
            mldsa,
            public,
        }
    }

    fn private_text(&self) -> Zeroizing<String> {
        let ed = Zeroizing::new(self.ed25519.to_bytes());
        let ml = self.mldsa.to_seed();
        Zeroizing::new(format!(
            "{PRIVATE_HEADER}\ncreated {}\ned25519-seed {}\nml-dsa-65-seed {}\n",
            crate::agent::now_utc(),
            STANDARD.encode(&ed[..]),
            STANDARD.encode(&ml[..]),
        ))
    }

    pub fn public(&self) -> &PublicKey {
        &self.public
    }

    /// Sign `message`: both algorithms, over the same context-bound message.
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        let ed = self.ed25519.sign(&ed25519_message(message));
        let ml = self
            .mldsa
            .expanded_key()
            .sign_deterministic(message, CONTEXT)
            .expect("the context is shorter than 256 bytes");
        let mut out = Vec::new();
        put_string(&mut out, ALGORITHM.as_bytes());
        put_string(&mut out, &ed.to_bytes());
        put_string(&mut out, ml.encode().as_slice());
        out
    }
}

impl PublicKey {
    /// The key blob (see the module documentation).
    pub fn to_blob(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_string(&mut out, ALGORITHM.as_bytes());
        put_string(&mut out, self.ed25519.as_bytes());
        put_string(&mut out, self.mldsa.encode().as_slice());
        out
    }

    pub fn from_blob(blob: &[u8]) -> Result<Self> {
        let mut rest = blob;
        let alg = take_string(&mut rest)?;
        if alg != ALGORITHM.as_bytes() {
            bail!("not a {ALGORITHM} key");
        }
        let ed: [u8; 32] = take_string(&mut rest)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("the Ed25519 key is not 32 bytes"))?;
        let ml = take_string(&mut rest)?;
        if !rest.is_empty() {
            bail!("trailing bytes after the key");
        }
        let ml = ml_dsa::EncodedVerifyingKey::<MlDsa65>::try_from(ml)
            .map_err(|_| anyhow::anyhow!("the ML-DSA-65 key has the wrong length"))?;
        Ok(Self {
            ed25519: ed25519_dalek::VerifyingKey::from_bytes(&ed)
                .map_err(|_| anyhow::anyhow!("invalid Ed25519 key"))?,
            mldsa: ml_dsa::VerifyingKey::decode(&ml),
        })
    }

    /// `SHA256:<unpadded base64>`, as OpenSSH prints fingerprints.
    pub fn fingerprint(&self) -> String {
        format!(
            "SHA256:{}",
            STANDARD_NO_PAD.encode(self.fingerprint_bytes())
        )
    }

    /// The SHA-256 of the key blob, which the fingerprint shows.
    pub fn fingerprint_bytes(&self) -> [u8; 32] {
        Sha256::digest(self.to_blob()).into()
    }

    /// The public key file's line.
    pub fn to_line(&self, comment: &str) -> String {
        let comment = comment.trim();
        let mut line = format!("{ALGORITHM} {}", STANDARD.encode(self.to_blob()));
        if !comment.is_empty() {
            line.push(' ');
            line.push_str(comment);
        }
        line.push('\n');
        line
    }

    pub fn parse_line(line: &str) -> Result<Self> {
        let mut parts = line.split_whitespace();
        if parts.next() != Some(ALGORITHM) {
            bail!("not a {ALGORITHM} public key");
        }
        let blob = STANDARD
            .decode(parts.next().context("no key after the algorithm")?)
            .context("the key is not base64")?;
        Self::from_blob(&blob)
    }

    /// Check a signature made by [`InstanceKey::sign`]: both halves must hold.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let mut rest = signature;
        let (Ok(alg), Ok(ed), Ok(ml)) = (
            take_string(&mut rest),
            take_string(&mut rest),
            take_string(&mut rest),
        ) else {
            return false;
        };
        if alg != ALGORITHM.as_bytes() || !rest.is_empty() {
            return false;
        }
        let Ok(ed) = ed25519_dalek::Signature::from_slice(ed) else {
            return false;
        };
        let Ok(ml) = ml_dsa::EncodedSignature::<MlDsa65>::try_from(ml) else {
            return false;
        };
        let Some(ml) = ml_dsa::Signature::<MlDsa65>::decode(&ml) else {
            return false;
        };
        self.ed25519
            .verify_strict(&ed25519_message(message), &ed)
            .is_ok()
            && self.mldsa.verify_with_context(message, CONTEXT, &ml)
    }
}

/// Ed25519 has no context parameter: prefix the context, length first.
fn ed25519_message(message: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(1 + CONTEXT.len() + message.len());
    m.push(CONTEXT.len() as u8);
    m.extend_from_slice(CONTEXT);
    m.extend_from_slice(message);
    m
}

pub(crate) fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

pub(crate) fn take_string<'a>(rest: &mut &'a [u8]) -> Result<&'a [u8]> {
    if rest.len() < 4 {
        bail!("truncated key data");
    }
    let len = u32::from_be_bytes(rest[..4].try_into()?) as usize;
    if rest.len() - 4 < len {
        bail!("truncated key data");
    }
    let s = &rest[4..4 + len];
    *rest = &rest[4 + len..];
    Ok(s)
}

/// `user@host`, for the public key file.
fn comment() -> String {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default();
    let host = fs::read_to_string("/etc/hostname")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_default();
    match (user.is_empty(), host.is_empty()) {
        (false, false) => format!("ghvisualize {user}@{host}"),
        _ => "ghvisualize".to_string(),
    }
}

pub(crate) fn create_dir_private(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
    }
}

pub(crate) fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

/// Like ssh, refuse a private key others can read.
pub(crate) fn check_private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)
            .with_context(|| format!("reading {}", path.display()))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            bail!(
                "{} is readable by others (mode {:o}); run `chmod 600` on it",
                path.display(),
                mode & 0o777
            );
        }
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ghvisualize-instance-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn created_once_and_loaded_back() {
        let dir = scratch("create");
        let a = InstanceKey::load_or_create_in(&dir).unwrap();
        let b = InstanceKey::load_or_create_in(&dir).unwrap();
        assert_eq!(a.public(), b.public());
        let fp = a.public().fingerprint();
        assert!(fp.starts_with("SHA256:") && fp.len() == 7 + 43, "{fp}");

        let line = fs::read_to_string(dir.join("instance_key.pub")).unwrap();
        assert!(line.starts_with(ALGORITHM));
        assert_eq!(&PublicKey::parse_line(&line).unwrap(), a.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir.join("instance_key")), 0o600);
            assert_eq!(mode(&dir), 0o700);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn signatures_need_both_halves() {
        let dir = scratch("sign");
        let key = InstanceKey::load_or_create_in(&dir).unwrap();
        let sig = key.sign(b"hello");
        assert!(key.public().verify(b"hello", &sig));
        assert!(!key.public().verify(b"hullo", &sig));

        // Flip a byte in the Ed25519 half, then in the ML-DSA half.
        let ed_at = 4 + ALGORITHM.len() + 4 + 3;
        let mut bad = sig.clone();
        bad[ed_at] ^= 1;
        assert!(!key.public().verify(b"hello", &bad));
        let mut bad = sig.clone();
        let last = bad.len() - 100;
        bad[last] ^= 1;
        assert!(!key.public().verify(b"hello", &bad));
        assert!(!key.public().verify(b"hello", &sig[..sig.len() - 1]));

        // Another instance's key does not verify it.
        let other = InstanceKey::load_or_create_in(&scratch("other")).unwrap();
        assert!(!other.public().verify(b"hello", &sig));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(scratch("other"));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_readable_private_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("perms");
        InstanceKey::load_or_create_in(&dir).unwrap();
        let path = dir.join("instance_key");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let err = InstanceKey::load_or_create_in(&dir).err().unwrap();
        assert!(err.to_string().contains("chmod 600"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_creation_agrees_on_one_key() {
        let dir = scratch("race");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    InstanceKey::load_or_create_in(&dir)
                        .unwrap()
                        .public()
                        .fingerprint()
                })
            })
            .collect();
        let fps: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(fps.iter().all(|f| f == &fps[0]), "{fps:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
