// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Pairing this instance with another one (a phone) over a drop-box store.
//!
//! 1. The desktop makes a [`PairingOffer`]: the bucket, a fresh random
//!    folder (prefix) for the pairing, its own fingerprint and a one-time
//!    32-byte secret, and optionally bucket credentials for the phone. It is
//!    shown as a QR code ([`PairingOffer::to_uri`]); the desktop publishes
//!    its full public key at `<prefix>/keys/<id>.pub` ([`publish_offer`]).
//!    The QR code holds only the fingerprint: hybrid public keys are too
//!    large to scan reliably.
//! 2. The phone scans it, fetches the desktop's public key and checks it
//!    against the fingerprint (pinning it), then drops a pairing request at
//!    `<prefix>/pairing/<id>.req` ([`make_request`]): its public key, signed
//!    with its own key and authenticated with the one-time secret, so only
//!    someone who saw the QR code can make one.
//! 3. The desktop finds requests ([`find_requests`]), and the user compares
//!    the phone's fingerprint on both screens before trusting it
//!    ([`accept`]), which pins the phone in `instance/peers.json`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::dropbox::{BlobStore, S3Config, short_id};
use crate::instance_key::{InstanceKey, PublicKey, put_string, take_string};

const URI_SCHEME: &str = "ghvisualize-pair:1";
const REQUEST_LABEL: &str = "ghvisualize-pair-request-v1";

/// What the QR code carries.
#[derive(Clone, Debug, PartialEq)]
pub struct PairingOffer {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub path_style: bool,
    /// The pairing's folder in the bucket.
    pub prefix: String,
    /// SHA-256 of the desktop's public key blob.
    pub fingerprint: [u8; 32],
    secret: [u8; 32],
    /// Bucket credentials for the phone (ideally limited to `prefix`).
    pub phone_access_key: Option<String>,
    pub phone_secret_key: Option<String>,
}

impl PairingOffer {
    /// A new offer for `me` in `config`'s bucket, with a fresh prefix and
    /// secret.
    pub fn new(
        config: &S3Config,
        me: &InstanceKey,
        phone_credentials: Option<(String, String)>,
    ) -> Result<Self> {
        let mut random = Zeroizing::new([0u8; 48]);
        getrandom::fill(&mut random[..]).context("no randomness for a pairing")?;
        let (ak, sk) = phone_credentials.unzip();
        Ok(Self {
            endpoint: config.endpoint.clone(),
            region: config.region.clone(),
            bucket: config.bucket.clone(),
            path_style: config.path_style,
            prefix: format!("ghvisualize/{}", hex(&random[..16])),
            fingerprint: me.public().fingerprint_bytes(),
            secret: random[16..48].try_into().expect("32 bytes"),
            phone_access_key: ak,
            phone_secret_key: sk,
        })
    }

    /// `ghvisualize-pair:1?e=…&r=…&b=…&ps=0&p=…&fp=…&s=…[&ak=…&sk=…]`
    pub fn to_uri(&self) -> String {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        q.append_pair("e", &self.endpoint)
            .append_pair("r", &self.region)
            .append_pair("b", &self.bucket)
            .append_pair("ps", if self.path_style { "1" } else { "0" })
            .append_pair("p", &self.prefix)
            .append_pair("fp", &URL_SAFE_NO_PAD.encode(self.fingerprint))
            .append_pair("s", &URL_SAFE_NO_PAD.encode(self.secret));
        if let (Some(ak), Some(sk)) = (&self.phone_access_key, &self.phone_secret_key) {
            q.append_pair("ak", ak).append_pair("sk", sk);
        }
        format!("{URI_SCHEME}?{}", q.finish())
    }

    pub fn from_uri(uri: &str) -> Result<Self> {
        let query = uri
            .strip_prefix(URI_SCHEME)
            .and_then(|r| r.strip_prefix('?'))
            .context("not a ghvisualize pairing code")?;
        let mut get = std::collections::HashMap::new();
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            get.insert(k.into_owned(), v.into_owned());
        }
        let field = |k: &str| {
            get.get(k)
                .cloned()
                .with_context(|| format!("no {k} in the code"))
        };
        let bytes32 = |k: &str| -> Result<[u8; 32]> {
            URL_SAFE_NO_PAD
                .decode(field(k)?)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("{k} is not 32 bytes"))
        };
        Ok(Self {
            endpoint: field("e")?,
            region: field("r")?,
            bucket: field("b")?,
            path_style: field("ps")? == "1",
            prefix: field("p")?,
            fingerprint: bytes32("fp")?,
            secret: bytes32("s")?,
            phone_access_key: get.get("ak").cloned(),
            phone_secret_key: get.get("sk").cloned(),
        })
    }

    fn key_object(&self, who: &PublicKey) -> String {
        format!("{}/keys/{}.pub", self.prefix, short_id(who))
    }

    fn request_dir(&self) -> String {
        format!("{}/pairing/", self.prefix)
    }
}

/// Desktop: make the full public key available for the phone to check.
pub fn publish_offer(store: &impl BlobStore, offer: &PairingOffer, me: &InstanceKey) -> Result<()> {
    store.put(
        &offer.key_object(me.public()),
        me.public().to_line("ghvisualize").as_bytes(),
    )
}

/// Phone: fetch the desktop's key and check it against the code.
pub fn fetch_desktop_key(store: &impl BlobStore, offer: &PairingOffer) -> Result<PublicKey> {
    let id = hex(&offer.fingerprint[..16]);
    let bytes = store
        .get(&format!("{}/keys/{id}.pub", offer.prefix))?
        .context("the desktop's key is not in the bucket")?;
    let key = PublicKey::parse_line(std::str::from_utf8(&bytes)?)?;
    if key.fingerprint_bytes() != offer.fingerprint {
        bail!("the key in the bucket does not match the pairing code");
    }
    Ok(key)
}

fn request_body(phone: &PublicKey, desktop_fp: &[u8; 32]) -> Vec<u8> {
    let mut body = Vec::new();
    put_string(&mut body, REQUEST_LABEL.as_bytes());
    put_string(&mut body, &phone.to_blob());
    put_string(&mut body, desktop_fp);
    body
}

fn mac(secret: &[u8; 32], body: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(secret).expect("any key length");
    m.update(body);
    m.finalize().into_bytes().to_vec()
}

/// Phone: drop a pairing request for the desktop.
pub fn make_request(
    store: &impl BlobStore,
    offer: &PairingOffer,
    phone: &InstanceKey,
) -> Result<()> {
    let body = request_body(phone.public(), &offer.fingerprint);
    let mut out = body.clone();
    put_string(&mut out, &mac(&offer.secret, &body));
    put_string(&mut out, &phone.sign(&body));
    store.put(
        &format!("{}{}.req", offer.request_dir(), short_id(phone.public())),
        &out,
    )
}

/// A verified pairing request, waiting for the user.
#[derive(Clone, Debug)]
pub struct PairRequest {
    pub phone: PublicKey,
    object: String,
}

/// Desktop: the valid requests in the pairing folder. Invalid ones (wrong
/// secret, bad signature, garbage) are deleted.
pub fn find_requests(store: &impl BlobStore, offer: &PairingOffer) -> Result<Vec<PairRequest>> {
    let mut out = Vec::new();
    for object in store.list(&offer.request_dir())? {
        let Some(bytes) = store.get(&object)? else {
            continue;
        };
        match check_request(&bytes, offer) {
            Ok(phone) => out.push(PairRequest { phone, object }),
            Err(_) => store.delete(&object)?,
        }
    }
    Ok(out)
}

fn check_request(bytes: &[u8], offer: &PairingOffer) -> Result<PublicKey> {
    let mut rest = bytes;
    if take_string(&mut rest)? != REQUEST_LABEL.as_bytes() {
        bail!("not a pairing request");
    }
    let phone = PublicKey::from_blob(take_string(&mut rest)?)?;
    if take_string(&mut rest)? != offer.fingerprint {
        bail!("for another desktop");
    }
    let body_len = bytes.len() - rest.len();
    let tag = take_string(&mut rest)?;
    let signature = take_string(&mut rest)?;
    if !rest.is_empty() {
        bail!("trailing bytes");
    }
    let body = &bytes[..body_len];
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(&offer.secret).expect("any key length");
    m.update(body);
    m.verify_slice(tag)
        .map_err(|_| anyhow::anyhow!("not made with this pairing code"))?;
    if !phone.verify(body, signature) {
        bail!("the phone's signature does not verify");
    }
    Ok(phone)
}

/// A paired instance, as kept in `instance/peers.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Peer {
    pub name: String,
    /// The public key line (see `instance_key`).
    pub public_key: String,
    pub fingerprint: String,
    /// The pairing's folder in the bucket.
    pub prefix: String,
    pub paired_at: String,
}

impl Peer {
    pub fn key(&self) -> Result<PublicKey> {
        PublicKey::parse_line(&self.public_key)
    }
}

pub fn peers_path() -> Option<PathBuf> {
    crate::instance_key::key_dir().map(|d| d.join("peers.json"))
}

pub fn load_peers(path: &Path) -> Result<Vec<Peer>> {
    match fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Desktop, after the user compared fingerprints: pin the phone, remove its
/// request.
pub fn accept(
    store: &impl BlobStore,
    offer: &PairingOffer,
    request: &PairRequest,
    name: &str,
    peers_path: &Path,
) -> Result<Peer> {
    let peer = Peer {
        name: name.trim().to_string(),
        public_key: request.phone.to_line("").trim().to_string(),
        fingerprint: request.phone.fingerprint(),
        prefix: offer.prefix.clone(),
        paired_at: crate::agent::now_utc(),
    };
    if let Some(dir) = peers_path.parent() {
        fs::create_dir_all(dir)?;
    }
    crate::agent::with_lock(peers_path, || {
        let mut peers = load_peers(peers_path)?;
        peers.retain(|p| p.fingerprint != peer.fingerprint);
        peers.push(peer.clone());
        crate::agent::write_atomic(peers_path, serde_json::to_string_pretty(&peers)?.as_bytes())
    })?;
    store.delete(&request.object)?;
    Ok(peer)
}

/// Desktop: refuse a request (it is deleted).
pub fn reject(store: &impl BlobStore, request: &PairRequest) -> Result<()> {
    store.delete(&request.object)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dropbox::DirStore;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ghvisualize-pairing-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn config() -> S3Config {
        S3Config {
            endpoint: "https://s3.eu-north-1.amazonaws.com".into(),
            region: "eu-north-1".into(),
            bucket: "my-bucket".into(),
            path_style: false,
            access_key: "AKIDDESKTOP".into(),
            secret_key: "desktop-secret".into(),
        }
    }

    #[test]
    fn the_code_round_trips_and_leaves_out_the_desktop_secret() {
        let me = InstanceKey::load_or_create_in(&scratch("uri")).unwrap();
        let offer = PairingOffer::new(
            &config(),
            &me,
            Some(("AKIDPHONE".into(), "phone/secret+x".into())),
        )
        .unwrap();
        let uri = offer.to_uri();
        assert!(uri.starts_with("ghvisualize-pair:1?"));
        assert!(
            !uri.contains("desktop-secret") && !uri.contains("AKIDDESKTOP"),
            "{uri}"
        );
        assert!(
            uri.len() < 400,
            "{} bytes: too dense for a QR code",
            uri.len()
        );
        assert_eq!(PairingOffer::from_uri(&uri).unwrap(), offer);
        assert!(PairingOffer::from_uri("https://example.com").is_err());
        let _ = fs::remove_dir_all(scratch("uri"));
    }

    #[test]
    fn a_phone_pairs_only_with_the_code() {
        let store_dir = scratch("store");
        let store = DirStore::new(&store_dir);
        let desktop = InstanceKey::load_or_create_in(&scratch("desktop")).unwrap();
        let phone = InstanceKey::load_or_create_in(&scratch("phone")).unwrap();
        let mallory = InstanceKey::load_or_create_in(&scratch("mallory")).unwrap();
        let offer = PairingOffer::new(&config(), &desktop, None).unwrap();
        publish_offer(&store, &offer, &desktop).unwrap();

        // The phone scans the code and pins the desktop's key.
        let scanned = PairingOffer::from_uri(&offer.to_uri()).unwrap();
        assert_eq!(
            &fetch_desktop_key(&store, &scanned).unwrap(),
            desktop.public()
        );
        make_request(&store, &scanned, &phone).unwrap();

        // Someone without the code: a guessed secret does not verify.
        let mut guessed = scanned.clone();
        guessed.secret = [7; 32];
        make_request(&store, &guessed, &mallory).unwrap();

        let found = find_requests(&store, &offer).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(&found[0].phone, phone.public());
        // The forged request was deleted.
        assert_eq!(store.list(&offer.request_dir()).unwrap().len(), 1);

        let peers = scratch("peers").join("peers.json");
        let peer = accept(&store, &offer, &found[0], "My phone", &peers).unwrap();
        assert_eq!(peer.fingerprint, phone.public().fingerprint());
        assert_eq!(load_peers(&peers).unwrap(), vec![peer.clone()]);
        assert_eq!(&peer.key().unwrap(), phone.public());
        assert!(find_requests(&store, &offer).unwrap().is_empty());

        // A key swapped in the bucket is caught by the fingerprint.
        publish_offer(&store, &offer, &mallory).unwrap();
        let id = hex(&offer.fingerprint[..16]);
        fs::copy(
            store_dir
                .join(&offer.prefix)
                .join("keys")
                .join(format!("{}.pub", short_id(mallory.public()))),
            store_dir
                .join(&offer.prefix)
                .join("keys")
                .join(format!("{id}.pub")),
        )
        .unwrap();
        assert!(fetch_desktop_key(&store, &scanned).is_err());
        for n in ["store", "desktop", "phone", "mallory", "peers"] {
            let _ = fs::remove_dir_all(scratch(n));
        }
    }
}
