// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Drop-box messaging between two paired instances through an untrusted
//! blob store: an S3-compatible bucket ([`S3Store`]), or a plain folder
//! ([`DirStore`], for tests and for folders a sync tool shares).
//!
//! Layout under the pairing's prefix:
//! ```text
//! <prefix>/certs/<fp>.cert        each side's current receiving-key certificate
//! <prefix>/to-<fp>/<random>.bin   sealed messages waiting for the instance <fp>
//! ```
//! `<fp>` is the first 16 bytes of an instance's fingerprint, in hex. Object
//! names are random, so they reveal nothing about the content or order.
//!
//! The store is not trusted: everything read from it is verified (receiving
//! key certificates against the peer's pinned instance key, messages by
//! [`sealed::open`]). Anything that does not verify is deleted and counted,
//! never returned. Each accepted message id is remembered ([`SeenIds`]) so a
//! message replayed into the store is rejected; messages older than the
//! memory, or dated far in the future, are rejected too.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::instance_key::{InstanceKey, PublicKey, check_private};
use crate::sealed::{self, KEEP_FOR, KemCert, ReceivingKeys};

/// The storage a mailbox uses: four object operations.
pub trait BlobStore {
    fn put(&self, key: &str, data: &[u8]) -> Result<()>;
    /// None when there is no such object.
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>>;
    /// The keys starting with `prefix`.
    fn list(&self, prefix: &str) -> Result<Vec<String>>;
    /// Deleting a missing object is not an error.
    fn delete(&self, key: &str) -> Result<()>;
}

impl<T: BlobStore> BlobStore for &T {
    fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        (*self).put(key, data)
    }
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        (*self).get(key)
    }
    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        (*self).list(prefix)
    }
    fn delete(&self, key: &str) -> Result<()> {
        (*self).delete(key)
    }
}

/// A folder as a blob store; keys are relative paths.
pub struct DirStore {
    root: PathBuf,
}

impl DirStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, key: &str) -> Result<PathBuf> {
        if key.is_empty()
            || key.starts_with('/')
            || key
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
        {
            bail!("invalid object key {key:?}");
        }
        Ok(self.root.join(key))
    }
}

impl BlobStore for DirStore {
    fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        let path = self.path(key)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        crate::agent::write_atomic(&path, data)
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        match fs::read(self.path(key)?) {
            Ok(d) => Ok(Some(d)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        // Prefixes here always end at a folder ("<p>/to-<fp>/").
        let dir = self.root.join(prefix.trim_end_matches('/'));
        let mut out = Vec::new();
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                out.push(format!("{}/{name}", prefix.trim_end_matches('/')));
            }
        }
        out.sort();
        Ok(out)
    }

    fn delete(&self, key: &str) -> Result<()> {
        match fs::remove_file(self.path(key)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

/// Where and how to reach a bucket. Kept in `instance/s3.json` (mode 0600,
/// since it holds the secret key).
#[derive(Clone, Serialize, Deserialize)]
pub struct S3Config {
    /// e.g. `https://s3.eu-north-1.amazonaws.com`, or an R2/B2/MinIO endpoint.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// Path-style URLs (`endpoint/bucket/key`), needed by MinIO and some others.
    #[serde(default)]
    pub path_style: bool,
    pub access_key: String,
    pub secret_key: String,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("path_style", &self.path_style)
            .field("access_key", &self.access_key)
            .finish_non_exhaustive()
    }
}

/// The bucket's name from what a user may paste: the name itself, an ARN
/// (`arn:aws:s3:::name`) or an `s3://name` URL, which consoles show
/// next to each other. Checked against S3's naming rules.
pub fn bucket_name(input: &str) -> Result<String> {
    let s = input.trim();
    let s = s.strip_prefix("arn:aws:s3:::").unwrap_or(s);
    let s = s.strip_prefix("s3://").unwrap_or(s);
    let s = s.trim_end_matches('/');
    let valid = (3..=63).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.ends_with(|c: char| c.is_ascii_alphanumeric());
    if !valid {
        bail!(
            "{input:?} is not a bucket name: use the bucket's name (3 to 63 lowercase \
             letters, digits, dots and hyphens), not a path, ARN of another kind or URL"
        );
    }
    Ok(s.to_string())
}

impl S3Config {
    pub fn path() -> Option<PathBuf> {
        crate::instance_key::key_dir().map(|d| d.join("s3.json"))
    }

    /// Write the configuration, readable only by the user (it holds the
    /// secret key): a 0600 temporary file, then renamed into place.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            crate::instance_key::create_dir_private(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let _ = fs::remove_file(&tmp);
        crate::instance_key::write_private(&tmp, serde_json::to_string_pretty(self)?.as_bytes())?;
        fs::rename(&tmp, path).with_context(|| format!("saving {}", path.display()))
    }

    /// Read the configuration; refused if others can read the file.
    pub fn load(path: &Path) -> Result<Self> {
        check_private(path)?;
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

/// An S3-compatible bucket, through presigned requests (SigV4).
pub struct S3Store {
    bucket: rusty_s3::Bucket,
    credentials: rusty_s3::Credentials,
    agent: ureq::Agent,
}

const SIGNED_FOR: Duration = Duration::from_secs(120);

impl S3Store {
    pub fn new(config: &S3Config) -> Result<Self> {
        let endpoint = url::Url::parse(config.endpoint.trim()).with_context(|| {
            format!(
                "the endpoint {:?} is not a URL (e.g. https://s3.eu-north-1.amazonaws.com)",
                config.endpoint
            )
        })?;
        if endpoint.path() != "/" || endpoint.query().is_some() {
            bail!(
                "the endpoint {:?} should be just the service address, without a path \
                 (the bucket goes in its own field)",
                config.endpoint
            );
        }
        let name = bucket_name(&config.bucket)?;
        if endpoint.scheme() != "https" && !is_local(&endpoint) {
            bail!("the endpoint must use https (plain http only for localhost)");
        }
        let style = if config.path_style {
            rusty_s3::UrlStyle::Path
        } else {
            rusty_s3::UrlStyle::VirtualHost
        };
        let dotted = name.contains('.');
        let bucket = rusty_s3::Bucket::new(endpoint, style, name, config.region.trim().to_string())
            .map_err(|e| {
                anyhow::anyhow!(
                    "invalid bucket settings: {e}{}",
                    if dotted && !config.path_style {
                        " (a bucket name with dots may need path-style URLs)"
                    } else {
                        ""
                    }
                )
            })?;
        // ring: builds without cmake (unlike aws-lc-rs), which keeps the snap
        // and Flatpak builds simple. Its TLS key exchange is not
        // post-quantum, hence the deprecation; that is acceptable here
        // because the messages are sealed end to end with a post-quantum
        // hybrid (see sealed.rs), so TLS only protects metadata.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(provider)
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            // S3 answers a bucket asked in the wrong region with a redirect
            // that has no Location header; report it instead of following.
            .max_redirects(0)
            .build()
            .new_agent();
        Ok(Self {
            bucket,
            credentials: rusty_s3::Credentials::new(&config.access_key, &config.secret_key),
            agent,
        })
    }
}

fn is_local(url: &url::Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

type Response = ureq::http::Response<ureq::Body>;

/// An error from a failed S3 response: its status and error code (S3
/// errors are XML with a <Code>; not the whole document), and, when S3
/// says the bucket lives in another region, which settings to use.
fn failure(what: &str, resp: &mut Response) -> anyhow::Error {
    let status = resp.status().as_u16();
    let region = resp
        .headers()
        .get("x-amz-bucket-region")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    s3_error(what, status, &body, region.as_deref())
}

fn s3_error(what: &str, status: u16, body: &str, region: Option<&str>) -> anyhow::Error {
    let code = body
        .split("<Code>")
        .nth(1)
        .and_then(|s| s.split("</Code>").next())
        .unwrap_or("");
    let wrong_region = matches!(status, 301 | 307 | 400)
        || matches!(code, "PermanentRedirect" | "AuthorizationHeaderMalformed");
    match region {
        Some(r) if wrong_region => anyhow::anyhow!(
            "{what}: HTTP {status} {code}: the bucket is in region {r}; set Region to {r} \
             and Endpoint to https://s3.{r}.amazonaws.com"
        ),
        _ => anyhow::anyhow!("{what}: HTTP {status} {code}"),
    }
}

impl BlobStore for S3Store {
    fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        use rusty_s3::S3Action;
        let url = self
            .bucket
            .put_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        let mut resp = self.agent.put(url.as_str()).send(data)?;
        if !resp.status().is_success() {
            return Err(failure("uploading to the bucket", &mut resp));
        }
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        use rusty_s3::S3Action;
        let url = self
            .bucket
            .get_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        let mut resp = self.agent.get(url.as_str()).call()?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(failure("downloading from the bucket", &mut resp));
        }
        // Messages are small; refuse anything absurd.
        let data = resp
            .body_mut()
            .with_config()
            .limit(16 << 20)
            .read_to_vec()?;
        Ok(Some(data))
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        use rusty_s3::S3Action;
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut action = self.bucket.list_objects_v2(Some(&self.credentials));
            action.with_prefix(prefix);
            if let Some(t) = &token {
                action.with_continuation_token(t.as_str());
            }
            let url = action.sign(SIGNED_FOR);
            let mut resp = self.agent.get(url.as_str()).call()?;
            if !resp.status().is_success() {
                return Err(failure("listing the bucket", &mut resp));
            }
            let body = resp
                .body_mut()
                .with_config()
                .limit(8 << 20)
                .read_to_string()?;
            let parsed = rusty_s3::actions::ListObjectsV2::parse_response(&body)
                .map_err(|e| anyhow::anyhow!("unexpected listing from the bucket: {e}"))?;
            out.extend(parsed.contents.into_iter().map(|c| c.key));
            match parsed.next_continuation_token {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => break,
            }
        }
        Ok(out)
    }

    fn delete(&self, key: &str) -> Result<()> {
        use rusty_s3::S3Action;
        let url = self
            .bucket
            .delete_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        let mut resp = self.agent.delete(url.as_str()).call()?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            return Err(failure("deleting from the bucket", &mut resp));
        }
        Ok(())
    }
}

/// The message ids already accepted from a peer, with when they were sent,
/// so replays are rejected. Kept for [`KEEP_FOR`] plus a day; older messages
/// are rejected outright, so forgetting their ids is safe.
#[derive(Default, Serialize, Deserialize)]
pub struct SeenIds {
    ids: BTreeMap<String, u64>,
}

/// Allowed clock difference for messages dated in the future.
const MAX_SKEW: u64 = 600;

impl SeenIds {
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(t) => {
                serde_json::from_str(&t).with_context(|| format!("parsing {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        crate::agent::write_atomic(path, serde_json::to_string(self)?.as_bytes())
    }

    /// Accept a message (remembering its id) or say why not.
    pub fn accept(&mut self, id: &[u8; 16], sent_at: u64, now: u64) -> Result<(), &'static str> {
        if sent_at > now + MAX_SKEW {
            return Err("dated in the future");
        }
        if now.saturating_sub(sent_at) > KEEP_FOR {
            return Err("too old");
        }
        let key = hex(id);
        if self.ids.contains_key(&key) {
            return Err("already received (replayed)");
        }
        self.ids.insert(key, sent_at);
        let horizon = now.saturating_sub(KEEP_FOR + 24 * 3600);
        self.ids.retain(|_, t| *t >= horizon);
        Ok(())
    }
}

/// A message taken from the mailbox.
#[derive(Debug, PartialEq)]
pub struct Received {
    pub plaintext: Vec<u8>,
    pub sent_at: u64,
}

/// What one [`Mailbox::receive`] found.
#[derive(Debug, Default, PartialEq)]
pub struct Delivery {
    pub messages: Vec<Received>,
    /// Objects that did not verify or were replays; deleted, with the reason.
    pub rejected: Vec<String>,
}

/// One side of a pairing.
pub struct Mailbox<'a, S: BlobStore> {
    store: S,
    prefix: String,
    me: &'a InstanceKey,
    keys: &'a ReceivingKeys,
    peer: PublicKey,
    seen_path: PathBuf,
}

/// First 16 bytes of an instance fingerprint, in hex: its name in the store.
pub fn short_id(key: &PublicKey) -> String {
    hex(&key.fingerprint_bytes()[..16])
}

impl<'a, S: BlobStore> Mailbox<'a, S> {
    /// `prefix` is the pairing's folder in the store; `seen_path` where this
    /// side remembers accepted message ids from `peer`.
    pub fn new(
        store: S,
        prefix: &str,
        me: &'a InstanceKey,
        keys: &'a ReceivingKeys,
        peer: PublicKey,
        seen_path: PathBuf,
    ) -> Self {
        Self {
            store,
            prefix: prefix.trim_matches('/').to_string(),
            me,
            keys,
            peer,
            seen_path,
        }
    }

    fn cert_key(&self, who: &PublicKey) -> String {
        format!("{}/certs/{}.cert", self.prefix, short_id(who))
    }

    fn inbox_of(&self, who: &PublicKey) -> String {
        format!("{}/to-{}/", self.prefix, short_id(who))
    }

    /// Publish this side's current receiving-key certificate.
    pub fn publish_cert(&self) -> Result<()> {
        self.store.put(
            &self.cert_key(self.me.public()),
            &self.keys.current().to_bytes(),
        )
    }

    /// The peer's current receiving key, verified against its pinned key.
    pub fn peer_key(&self, now: u64) -> Result<(KemCert, x_wing::EncapsulationKey)> {
        let bytes = self
            .store
            .get(&self.cert_key(&self.peer))?
            .context("the peer has not published a receiving key yet")?;
        let cert = KemCert::from_bytes(&bytes)?;
        let key = cert.verify(&self.peer, now)?;
        Ok((cert, key))
    }

    /// Seal `plaintext` for the peer and drop it in its inbox.
    pub fn send(&self, plaintext: &[u8], now: u64) -> Result<()> {
        let (cert, key) = self.peer_key(now)?;
        self.send_to(&cert, &key, plaintext, now)
    }

    /// Like [`Mailbox::send`], to a receiving key already fetched with
    /// [`Mailbox::peer_key`] (for sending several messages at once).
    pub fn send_to(
        &self,
        cert: &KemCert,
        key: &x_wing::EncapsulationKey,
        plaintext: &[u8],
        now: u64,
    ) -> Result<()> {
        let message = sealed::seal(self.me, cert, key, plaintext, now)?;
        let mut name = [0u8; 16];
        getrandom::fill(&mut name).context("no randomness for an object name")?;
        let object = format!("{}{}.bin", self.inbox_of(&self.peer), hex(&name));
        self.store.put(&object, &message)
    }

    /// Take every message waiting for this side: verify, check for replays,
    /// delete it from the store, and return the good ones oldest first.
    pub fn receive(&self, now: u64) -> Result<Delivery> {
        let mut messages = Vec::new();
        let rejected = self.receive_each(now, |m| {
            messages.push(m);
            Ok(())
        })?;
        Ok(Delivery { messages, rejected })
    }

    /// Take every message waiting for this side, oldest first: verify it,
    /// check for replays, hand it to `handle`, then remember its id and
    /// delete it. A message is gone from the store only once `handle` has
    /// dealt with it: when `handle` fails, that message and the later ones
    /// stay for the next call, and the error is returned. Returns the
    /// objects that did not verify or were replays (deleted), with why.
    pub fn receive_each(
        &self,
        now: u64,
        mut handle: impl FnMut(Received) -> Result<()>,
    ) -> Result<Vec<String>> {
        let mut seen = SeenIds::load(&self.seen_path)?;
        let mut rejected = Vec::new();
        let mut good = Vec::new();
        for object in self.store.list(&self.inbox_of(self.me.public()))? {
            let Some(bytes) = self.store.get(&object)? else {
                continue; // deleted meanwhile
            };
            match sealed::open(self.keys, &self.peer, &bytes) {
                Ok(opened) => good.push((object, opened)),
                Err(e) => {
                    rejected.push(format!("{object}: {e}"));
                    self.store.delete(&object)?;
                }
            }
        }
        good.sort_by_key(|(_, opened)| opened.sent_at);
        for (object, opened) in good {
            match seen.accept(&opened.message_id, opened.sent_at, now) {
                Ok(()) => handle(Received {
                    plaintext: opened.plaintext,
                    sent_at: opened.sent_at,
                })?,
                Err(why) => rejected.push(format!("{object}: {why}")),
            }
            // Save before deleting: a crash then can't let a replay in.
            seen.save(&self.seen_path)?;
            self.store.delete(&object)?;
        }
        Ok(rejected)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ghvisualize-dropbox-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    struct Side {
        dir: PathBuf,
        instance: InstanceKey,
        keys: ReceivingKeys,
    }

    fn side(name: &str) -> Side {
        let dir = scratch(name);
        let instance = InstanceKey::load_or_create_in(&dir).unwrap();
        let keys = ReceivingKeys::load_or_rotate_in(&dir.join("kem"), &instance, T).unwrap();
        Side {
            dir,
            instance,
            keys,
        }
    }

    fn mailbox<'a>(me: &'a Side, peer: &Side, store: &Path) -> Mailbox<'a, DirStore> {
        Mailbox::new(
            DirStore::new(store),
            "pair/abc",
            &me.instance,
            &me.keys,
            peer.instance.public().clone(),
            me.dir.join("seen.json"),
        )
    }

    #[test]
    fn messages_travel_both_ways_and_are_taken_out() {
        let store = scratch("store");
        let desktop = side("m-desktop");
        let phone = side("m-phone");
        let d = mailbox(&desktop, &phone, &store);
        let p = mailbox(&phone, &desktop, &store);
        assert!(d.send(b"x", T).is_err()); // the phone has not published yet
        d.publish_cert().unwrap();
        p.publish_cert().unwrap();

        d.send(b"first", T).unwrap();
        d.send(b"second", T + 1).unwrap();
        p.send(b"reply", T + 2).unwrap();

        let got = p.receive(T + 10).unwrap();
        let texts: Vec<_> = got.messages.iter().map(|m| m.plaintext.clone()).collect();
        assert_eq!(texts, vec![b"first".to_vec(), b"second".to_vec()]);
        assert!(got.rejected.is_empty());
        assert_eq!(p.receive(T + 11).unwrap(), Delivery::default()); // taken out

        let back = d.receive(T + 10).unwrap();
        assert_eq!(back.messages[0].plaintext, b"reply");
        let _ = fs::remove_dir_all(&store);
        let _ = fs::remove_dir_all(&desktop.dir);
        let _ = fs::remove_dir_all(&phone.dir);
    }

    #[test]
    fn replays_forgeries_and_stale_messages_are_rejected() {
        let store = scratch("r-store");
        let desktop = side("r-desktop");
        let phone = side("r-phone");
        let mallory = side("r-mallory");
        let d = mailbox(&desktop, &phone, &store);
        let p = mailbox(&phone, &desktop, &store);
        p.publish_cert().unwrap();

        d.send(b"once", T).unwrap();
        // Keep a copy of the object, as someone with bucket access could.
        let inbox = store
            .join("pair/abc")
            .join(format!("to-{}", short_id(phone.instance.public())));
        let object = fs::read_dir(&inbox)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let copy = fs::read(&object).unwrap();
        assert_eq!(p.receive(T + 5).unwrap().messages.len(), 1);

        // Replayed under another name: rejected and deleted.
        fs::write(inbox.join("replay.bin"), &copy).unwrap();
        let got = p.receive(T + 6).unwrap();
        assert!(got.messages.is_empty());
        assert!(got.rejected[0].contains("replayed"), "{:?}", got.rejected);
        assert!(!inbox.join("replay.bin").exists());

        // From someone else posing as the desktop: rejected.
        let m = mailbox(&mallory, &phone, &store);
        m.send(b"evil", T).unwrap();
        let got = p.receive(T + 7).unwrap();
        assert!(got.messages.is_empty());
        assert!(
            got.rejected[0].contains("another instance"),
            "{:?}",
            got.rejected
        );

        // Garbage: rejected. A forged receiving key: the desktop won't send.
        fs::write(inbox.join("junk.bin"), b"junk").unwrap();
        assert_eq!(p.receive(T + 8).unwrap().rejected.len(), 1);
        mailbox(&mallory, &desktop, &store).publish_cert().unwrap();
        let fake = store
            .join("pair/abc/certs")
            .join(format!("{}.cert", short_id(mallory.instance.public())));
        fs::copy(
            &fake,
            store
                .join("pair/abc/certs")
                .join(format!("{}.cert", short_id(phone.instance.public()))),
        )
        .unwrap();
        assert!(d.send(b"to a fake key", T).is_err());

        // Dated too far ahead, or older than the replay memory.
        let mut seen = SeenIds::default();
        assert!(seen.accept(&[1; 16], T + MAX_SKEW + 1, T).is_err());
        assert!(seen.accept(&[2; 16], T - KEEP_FOR - 1, T).is_err());
        assert!(seen.accept(&[3; 16], T, T).is_ok());
        for dir in [&store, &desktop.dir, &phone.dir, &mallory.dir] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_message_stays_until_it_is_handled() {
        let store = scratch("h-store");
        let desktop = side("h-desktop");
        let phone = side("h-phone");
        let d = mailbox(&desktop, &phone, &store);
        let p = mailbox(&phone, &desktop, &store);
        d.publish_cert().unwrap();
        p.send(b"one", T).unwrap();
        p.send(b"two", T + 1).unwrap();

        // The handler fails on the second: the first is done, the second stays.
        let mut got = Vec::new();
        let err = d
            .receive_each(T + 5, |m| {
                if m.plaintext == b"two" {
                    bail!("disk full");
                }
                got.push(m.plaintext);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "disk full");
        assert_eq!(got, vec![b"one".to_vec()]);
        // Next time only the second comes, once, and is not taken as a replay.
        let again = d.receive(T + 6).unwrap();
        assert_eq!(again.messages.len(), 1);
        assert_eq!(again.messages[0].plaintext, b"two");
        assert!(again.rejected.is_empty(), "{:?}", again.rejected);
        assert_eq!(d.receive(T + 7).unwrap(), Delivery::default());
        for dir in [&store, &desktop.dir, &phone.dir] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn bucket_names_are_cleaned_and_checked() {
        for ok in [
            "leakingmemory-ghvisualize",
            "arn:aws:s3:::leakingmemory-ghvisualize",
            "s3://leakingmemory-ghvisualize/",
            "  leakingmemory-ghvisualize  ",
        ] {
            assert_eq!(
                bucket_name(ok).unwrap(),
                "leakingmemory-ghvisualize",
                "{ok}"
            );
        }
        for bad in [
            "My_Bucket",
            "ab",
            "-x-bucket",
            "bucket/path",
            "https://example.com/b",
        ] {
            assert!(bucket_name(bad).is_err(), "{bad}");
        }
        // The ARN from the console works end to end.
        let config = S3Config {
            endpoint: "https://s3.us-east-1.amazonaws.com".into(),
            region: "us-east-1".into(),
            bucket: "arn:aws:s3:::leakingmemory-ghvisualize".into(),
            path_style: false,
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "secret".into(),
        };
        assert!(S3Store::new(&config).is_ok());
        let with_path = S3Config {
            endpoint: "https://s3.us-east-1.amazonaws.com/leakingmemory-ghvisualize".into(),
            ..config
        };
        let err = S3Store::new(&with_path).err().unwrap().to_string();
        assert!(err.contains("without a path"), "{err}");
    }

    #[test]
    fn a_bucket_in_another_region_says_which() {
        let body = "<Error><Code>PermanentRedirect</Code><Message>…</Message></Error>";
        let e = s3_error("listing the bucket", 301, body, Some("us-east-2")).to_string();
        assert!(e.contains("PermanentRedirect"), "{e}");
        assert!(e.contains("set Region to us-east-2"), "{e}");
        assert!(e.contains("https://s3.us-east-2.amazonaws.com"), "{e}");
        let denied = "<Error><Code>AccessDenied</Code></Error>";
        let e = s3_error("listing the bucket", 403, denied, Some("us-east-2")).to_string();
        assert_eq!(e, "listing the bucket: HTTP 403 AccessDenied");
    }

    #[test]
    fn dir_store_refuses_escaping_keys() {
        let s = DirStore::new(scratch("keys"));
        for bad in ["", "/etc/passwd", "a/../b", "a//b", "./a"] {
            assert!(s.put(bad, b"x").is_err(), "{bad}");
        }
    }

    #[test]
    fn s3_requests_are_presigned_for_the_bucket() {
        use rusty_s3::S3Action;
        let config = S3Config {
            endpoint: "https://s3.eu-north-1.amazonaws.com".into(),
            region: "eu-north-1".into(),
            bucket: "my-bucket".into(),
            path_style: false,
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "secret".into(),
        };
        let store = S3Store::new(&config).unwrap();
        let url = store
            .bucket
            .put_object(Some(&store.credentials), "pair/to-ab/x.bin")
            .sign(SIGNED_FOR);
        assert_eq!(
            url.host_str(),
            Some("my-bucket.s3.eu-north-1.amazonaws.com")
        );
        assert_eq!(url.path(), "/pair/to-ab/x.bin");
        let q = url.query().unwrap();
        assert!(q.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"), "{q}");
        assert!(q.contains("X-Amz-Signature="), "{q}");
        assert!(q.contains("X-Amz-Expires=120"), "{q}");
        assert!(!format!("{config:?}").contains("secret")); // never logged

        let plain = S3Config {
            endpoint: "http://example.com".into(),
            ..config.clone()
        };
        assert!(S3Store::new(&plain).is_err()); // no plain http
        let local = S3Config {
            endpoint: "http://localhost:9000".into(),
            path_style: true,
            ..config
        };
        assert!(S3Store::new(&local).is_ok());
    }

    /// Against a real bucket:
    /// GHVISUALIZE_S3_TEST=<path to an s3.json> cargo test --lib live_bucket -- --ignored
    #[test]
    #[ignore]
    fn live_bucket() {
        let path = std::env::var("GHVISUALIZE_S3_TEST").unwrap();
        let store = S3Store::new(&S3Config::load(Path::new(&path)).unwrap()).unwrap();
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).unwrap();
        let prefix = format!("ghvisualize-test-{}/", hex(&id));
        store.put(&format!("{prefix}a.bin"), b"hello").unwrap();
        assert_eq!(store.list(&prefix).unwrap(), vec![format!("{prefix}a.bin")]);
        assert_eq!(
            store.get(&format!("{prefix}a.bin")).unwrap().as_deref(),
            Some(&b"hello"[..])
        );
        store.delete(&format!("{prefix}a.bin")).unwrap();
        assert!(store.get(&format!("{prefix}a.bin")).unwrap().is_none());
        assert!(store.list(&prefix).unwrap().is_empty());
    }
}
