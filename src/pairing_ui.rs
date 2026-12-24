// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Settings → Phone pairing: the bucket's settings, a pairing QR code, and
//! confirming phones that answered it (see `pairing.rs`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, RichText, Sense, vec2};

use crate::dropbox::{BlobStore, Mailbox, S3Config, S3Store};
use crate::instance_key::InstanceKey;
use crate::pairing::{self, PairRequest, PairingOffer, Peer};
use crate::phone_sync::{self, PeerReport};
use crate::sealed::ReceivingKeys;

const POLL_EVERY: Duration = Duration::from_secs(5);

/// What one sync pass found: a report per paired phone, or why none ran.
type Pass = Result<Vec<PeerReport>, String>;

/// Lines kept in the sync activity log.
const LOG_LINES: usize = 30;

/// Syncs with the paired phones on a background thread (see
/// `phone_sync.rs`): when the app starts, every [`phone_sync::SYNC_EVERY`],
/// and at once when asked.
pub struct PhoneSync {
    wake: Sender<()>,
    rx: Receiver<Pass>,
    /// When the last pass ended, and what it found.
    last: Option<(SystemTime, Pass)>,
    /// What the passes did, oldest first: only passes that did something
    /// or failed in a new way.
    log: Vec<(SystemTime, String)>,
    /// The last failure logged for each phone ("" for the whole pass).
    failures: HashMap<String, String>,
    running: bool,
}

impl PhoneSync {
    pub fn start(ctx: &egui::Context) -> Self {
        let (wake, wake_rx) = channel::<()>();
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("phone-sync".into())
            .spawn(move || {
                loop {
                    let pass = phone_sync::sync_all().map_err(|e| format!("{e:#}"));
                    if tx.send(pass).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    match wake_rx.recv_timeout(phone_sync::SYNC_EVERY) {
                        Ok(()) | Err(RecvTimeoutError::Timeout) => {
                            // Several requests while a pass ran need one pass.
                            while wake_rx.try_recv().is_ok() {}
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            });
        let mut sync = Self {
            wake,
            rx,
            last: None,
            log: Vec::new(),
            failures: HashMap::new(),
            running: spawned.is_ok(),
        };
        if let Err(e) = spawned {
            sync.last = Some((SystemTime::now(), Err(format!("cannot start: {e}"))));
        }
        sync
    }

    /// Sync now rather than at the next turn.
    pub fn sync_now(&mut self) {
        if self.wake.send(()).is_ok() {
            self.running = true;
        }
    }

    /// Take what finished passes found. True when one applied something
    /// from a phone (questions or conversations changed).
    pub fn drain(&mut self) -> bool {
        let mut applied = false;
        while let Ok(pass) = self.rx.try_recv() {
            self.running = false;
            let now = SystemTime::now();
            match &pass {
                Ok(reports) => {
                    self.failures.remove("");
                    for r in reports {
                        applied |= !r.applied.is_empty();
                        let line = format!("{}: {}", r.name, r.summary());
                        let new = match &r.error {
                            // A failure is logged when it starts or changes.
                            Some(e) => {
                                self.failures.insert(r.fingerprint.clone(), e.clone())
                                    != Some(e.clone())
                            }
                            None => {
                                self.failures.remove(&r.fingerprint);
                                r.summary() != "up to date"
                            }
                        };
                        if new {
                            self.log.push((now, line));
                        }
                    }
                }
                Err(e) => {
                    if self.failures.insert(String::new(), e.clone()) != Some(e.clone()) {
                        self.log.push((now, format!("Sync failed: {e}")));
                    }
                }
            }
            let excess = self.log.len().saturating_sub(LOG_LINES);
            self.log.drain(..excess);
            self.last = Some((now, pass));
        }
        applied
    }

    /// Why the last pass failed, for all phones or for one; None when it
    /// worked (or there is no phone).
    pub fn failure(&self) -> Option<String> {
        match &self.last {
            Some((_, Err(e))) => Some(e.clone()),
            Some((_, Ok(reports))) => reports
                .iter()
                .find_map(|r| r.error.as_ref().map(|e| format!("{}: {e}", r.name))),
            None => None,
        }
    }

    /// What the last pass did for the phone with this fingerprint.
    fn report(&self, fingerprint: &str) -> Option<(SystemTime, &PeerReport)> {
        match &self.last {
            Some((t, Ok(reports))) => reports
                .iter()
                .find(|r| r.fingerprint == fingerprint)
                .map(|r| (*t, r)),
            _ => None,
        }
    }

    /// The sync's part of the pairing window, under the paired phones.
    fn status_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.running, egui::Button::new("Sync now"))
                .on_hover_text(format!(
                    "Send the open questions, conversations and your drafts to the phones and \
                     apply what the phones sent. Happens by itself every {} seconds.",
                    phone_sync::SYNC_EVERY.as_secs()
                ))
                .clicked()
            {
                self.sync_now();
            }
            if self.running {
                ui.spinner();
                ui.weak("Syncing…");
            }
        });
        if let Some((_, Err(e))) = &self.last {
            ui.colored_label(ui.visuals().error_fg_color, format!("Sync failed: {e}"));
        }
        if !self.log.is_empty() {
            egui::CollapsingHeader::new("Sync activity")
                .default_open(false)
                .show(ui, |ui| {
                    for (t, line) in self.log.iter().rev() {
                        ui.horizontal_wrapped(|ui| {
                            ui.weak(ago(*t));
                            ui.label(line);
                        });
                    }
                });
        }
    }
}

fn ago(t: SystemTime) -> String {
    let s = t.elapsed().unwrap_or_default().as_secs();
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", s / 60),
        _ => format!("{}h ago", s / 3600),
    }
}

enum Event {
    Status(String, bool),
    Offer(Box<PairingOffer>),
    Requests(Vec<PairRequest>),
    Accepted(Peer),
}

#[derive(Default)]
struct Form {
    endpoint: String,
    region: String,
    bucket: String,
    path_style: bool,
    access_key: String,
    secret_key: String,
    phone_access_key: String,
    phone_secret_key: String,
}

impl Form {
    fn config(&self) -> S3Config {
        S3Config {
            endpoint: self.endpoint.trim().to_string(),
            region: self.region.trim().to_string(),
            // Save the plain name even if an ARN or s3:// URL was pasted.
            bucket: crate::dropbox::bucket_name(&self.bucket)
                .unwrap_or_else(|_| self.bucket.trim().to_string()),
            path_style: self.path_style,
            access_key: self.access_key.trim().to_string(),
            secret_key: self.secret_key.trim().to_string(),
        }
    }
}

pub struct PairingWindow {
    pub open: bool,
    loaded: bool,
    form: Form,
    status: Option<(String, bool)>,
    busy: bool,
    offer: Option<PairingOffer>,
    /// (width, dark modules) of the QR code.
    qr: Option<(usize, Vec<bool>)>,
    requests: Vec<PairRequest>,
    names: Vec<String>,
    polling: bool,
    last_poll: Option<Instant>,
    peers: Vec<Peer>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
}

impl Default for PairingWindow {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            open: false,
            loaded: false,
            form: Form::default(),
            status: None,
            busy: false,
            offer: None,
            qr: None,
            requests: Vec::new(),
            names: Vec::new(),
            polling: false,
            last_poll: None,
            peers: Vec::new(),
            tx,
            rx,
        }
    }
}

fn config_path() -> Option<PathBuf> {
    S3Config::path()
}

impl PairingWindow {
    fn load(&mut self) {
        self.loaded = true;
        if let Some(path) = config_path().filter(|p| p.exists()) {
            match S3Config::load(&path) {
                Ok(c) => {
                    self.form = Form {
                        endpoint: c.endpoint,
                        region: c.region,
                        bucket: c.bucket,
                        path_style: c.path_style,
                        access_key: c.access_key,
                        secret_key: c.secret_key,
                        ..Form::default()
                    }
                }
                Err(e) => self.status = Some((format!("{e:#}"), true)),
            }
        }
        if self.form.region.is_empty() {
            self.form.region = "us-east-1".into();
        }
        self.reload_peers();
    }

    fn reload_peers(&mut self) {
        if let Some(path) = pairing::peers_path() {
            match pairing::load_peers(&path) {
                Ok(p) => self.peers = p,
                Err(e) => self.status = Some((format!("{e:#}"), true)),
            }
        }
    }

    fn save(&mut self) -> bool {
        let Some(path) = config_path() else {
            self.status = Some(("No data directory".into(), true));
            return false;
        };
        let result = self.form.config().save(&path);
        match result {
            Ok(()) => {
                self.status = Some((format!("Saved to {}", path.display()), false));
                true
            }
            Err(e) => {
                self.status = Some((format!("Saving failed: {e:#}"), true));
                false
            }
        }
    }

    /// Run `job` on a thread with a store for the current settings.
    fn spawn(
        &mut self,
        ctx: &egui::Context,
        job: impl FnOnce(S3Store, &Sender<Event>) -> anyhow::Result<()> + Send + 'static,
    ) {
        let config = self.form.config();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.busy = true;
        std::thread::spawn(move || {
            let result = S3Store::new(&config).and_then(|store| job(store, &tx));
            if let Err(e) = result {
                let _ = tx.send(Event::Status(format!("{e:#}"), true));
            }
            ctx.request_repaint();
        });
    }

    fn test_connection(&mut self, ctx: &egui::Context) {
        self.spawn(ctx, |store, tx| {
            let mut id = [0u8; 8];
            getrandom::fill(&mut id)?;
            let key = format!(
                "ghvisualize/connection-test-{}",
                id.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
            store.put(&key, b"ok")?;
            let listed = store.list("ghvisualize/connection-test-")?.contains(&key);
            let read = store.get(&key)?.as_deref() == Some(&b"ok"[..]);
            store.delete(&key)?;
            let ok = listed && read;
            let _ = tx.send(Event::Status(
                if ok {
                    "The bucket works: write, list, read and delete succeeded.".into()
                } else {
                    "The bucket answered, but the test object did not come back.".into()
                },
                !ok,
            ));
            Ok(())
        });
    }

    fn start_pairing(&mut self, ctx: &egui::Context) {
        let phone = (!self.form.phone_access_key.trim().is_empty()
            && !self.form.phone_secret_key.trim().is_empty())
        .then(|| {
            (
                self.form.phone_access_key.trim().to_string(),
                self.form.phone_secret_key.trim().to_string(),
            )
        });
        let config = self.form.config();
        self.spawn(ctx, move |store, tx| {
            let me = InstanceKey::load_or_create()?;
            let offer = PairingOffer::new(&config, &me, phone)?;
            pairing::publish_offer(&store, &offer, &me)?;
            let _ = tx.send(Event::Offer(Box::new(offer)));
            Ok(())
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(offer) = self.offer.clone() else {
            return;
        };
        self.polling = true;
        self.last_poll = Some(Instant::now());
        let config = self.form.config();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = S3Store::new(&config).and_then(|s| pairing::find_requests(&s, &offer));
            let _ = match result {
                Ok(r) => tx.send(Event::Requests(r)),
                Err(e) => tx.send(Event::Status(format!("Checking for phones: {e:#}"), true)),
            };
            ctx.request_repaint();
        });
    }

    fn accept(&mut self, ctx: &egui::Context, i: usize) {
        let (Some(offer), Some(request)) = (self.offer.clone(), self.requests.get(i).cloned())
        else {
            return;
        };
        let name = self.names.get(i).cloned().unwrap_or_default();
        let name = if name.trim().is_empty() {
            "Phone".to_string()
        } else {
            name
        };
        self.requests.remove(i);
        self.names.remove(i);
        self.spawn(ctx, move |store, tx| {
            let path = pairing::peers_path().ok_or_else(|| anyhow::anyhow!("no data directory"))?;
            let peer = pairing::accept(&store, &offer, &request, &name, &path)?;
            // Publish this side's receiving key so the phone can write at once.
            let me = InstanceKey::load_or_create()?;
            let keys = ReceivingKeys::load_or_rotate(&me)?;
            let seen = path.with_file_name(format!(
                "seen-{}.json",
                crate::dropbox::short_id(&peer.key()?)
            ));
            Mailbox::new(store, &offer.prefix, &me, &keys, peer.key()?, seen).publish_cert()?;
            let _ = tx.send(Event::Accepted(peer));
            Ok(())
        });
    }

    fn reject(&mut self, ctx: &egui::Context, i: usize) {
        let Some(request) = self.requests.get(i).cloned() else {
            return;
        };
        self.requests.remove(i);
        self.names.remove(i);
        self.spawn(ctx, move |store, tx| {
            pairing::reject(&store, &request)?;
            let _ = tx.send(Event::Status("Request rejected.".into(), false));
            Ok(())
        });
    }

    /// Take the workers' events. True when a phone was trusted.
    fn drain(&mut self) -> bool {
        let mut accepted = false;
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                Event::Status(s, err) => {
                    self.busy = false;
                    self.status = Some((s, err));
                }
                Event::Offer(offer) => {
                    self.busy = false;
                    self.qr = qrcode::QrCode::with_error_correction_level(
                        offer.to_uri(),
                        qrcode::EcLevel::M,
                    )
                    .ok()
                    .map(|c| {
                        let dark = c
                            .to_colors()
                            .iter()
                            .map(|m| *m == qrcode::Color::Dark)
                            .collect();
                        (c.width(), dark)
                    });
                    self.status = Some((
                        "Scan the code with the phone app. Phones that answer it appear below."
                            .into(),
                        false,
                    ));
                    self.offer = Some(*offer);
                    self.requests.clear();
                    self.names.clear();
                }
                Event::Requests(r) => {
                    self.polling = false;
                    for req in r {
                        if !self.requests.iter().any(|q| q.phone == req.phone) {
                            self.requests.push(req);
                            self.names.push(String::new());
                        }
                    }
                }
                Event::Accepted(peer) => {
                    self.busy = false;
                    self.status = Some((format!("Paired with {}.", peer.name), false));
                    self.reload_peers();
                    accepted = true;
                }
            }
        }
        accepted
    }

    pub fn show(&mut self, ctx: &egui::Context, sync: &mut PhoneSync) {
        if !self.open {
            return;
        }
        if !self.loaded {
            self.load();
        }
        if self.drain() {
            // Send the new phone what is open right away.
            sync.sync_now();
        }
        // While a code is shown, look for answers every few seconds.
        if self.offer.is_some() && !self.polling {
            let due = self.last_poll.is_none_or(|t| t.elapsed() >= POLL_EVERY);
            if due {
                self.poll(ctx);
            } else {
                ctx.request_repaint_after(POLL_EVERY);
            }
        }

        let mut open = self.open;
        egui::Window::new("Phone pairing")
            .open(&mut open)
            .default_width(520.0)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.contents(ui, ctx, sync));
            });
        self.open = open;
        if !self.open {
            // Closing stops showing the code and looking for answers.
            self.offer = None;
            self.qr = None;
        }
    }

    fn contents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, sync: &mut PhoneSync) {
        ui.label(
            "Pair a phone through an S3-compatible bucket (AWS S3, Cloudflare R2, Backblaze \
             B2, MinIO…). Everything in the bucket is encrypted and signed end to end; the \
             bucket only sees sizes and timing.",
        );
        ui.add_space(6.0);
        egui::CollapsingHeader::new(RichText::new("Bucket").strong())
            .default_open(self.form.bucket.is_empty())
            .show(ui, |ui| {
                egui::Grid::new("bucket-form")
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Endpoint");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.form.endpoint)
                                .hint_text("https://s3.eu-north-1.amazonaws.com")
                                .desired_width(320.0),
                        );
                        ui.end_row();
                        ui.label("Region");
                        ui.text_edit_singleline(&mut self.form.region);
                        ui.end_row();
                        ui.label("Bucket");
                        ui.text_edit_singleline(&mut self.form.bucket);
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(
                            &mut self.form.path_style,
                            "Path-style URLs (MinIO, some others)",
                        );
                        ui.end_row();
                        ui.label("Access key");
                        ui.text_edit_singleline(&mut self.form.access_key);
                        ui.end_row();
                        ui.label("Secret key");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.form.secret_key).password(true),
                        );
                        ui.end_row();
                    });
                ui.horizontal(|ui| {
                    let filled = !self.form.endpoint.trim().is_empty()
                        && !self.form.bucket.trim().is_empty()
                        && !self.form.access_key.trim().is_empty()
                        && !self.form.secret_key.trim().is_empty();
                    if ui.add_enabled(filled, egui::Button::new("Save")).clicked() {
                        self.save();
                    }
                    if ui
                        .add_enabled(filled && !self.busy, egui::Button::new("Test connection"))
                        .on_hover_text("Writes, lists, reads and deletes a small test object")
                        .clicked()
                    {
                        self.test_connection(ctx);
                    }
                });
                if let Some(p) = config_path() {
                    ui.weak(format!("Kept in {} (readable only by you)", p.display()));
                }
            });

        egui::CollapsingHeader::new(RichText::new("Pair a phone").strong())
            .default_open(true)
            .show(ui, |ui| {
                ui.label(
                    "Optional: bucket keys for the phone, best limited to this pairing's \
                     folder. They go into the QR code; without them, set up the phone's \
                     bucket access by hand.",
                );
                egui::Grid::new("phone-keys").num_columns(2).show(ui, |ui| {
                    ui.label("Phone access key");
                    ui.text_edit_singleline(&mut self.form.phone_access_key);
                    ui.end_row();
                    ui.label("Phone secret key");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.form.phone_secret_key).password(true),
                    );
                    ui.end_row();
                });
                let ready = !self.form.bucket.trim().is_empty() && !self.busy;
                let label = if self.offer.is_some() {
                    "New pairing code"
                } else {
                    "Show pairing code"
                };
                if ui.add_enabled(ready, egui::Button::new(label)).clicked() && self.save() {
                    self.start_pairing(ctx);
                }
                if let (Some(offer), Some((width, dark))) = (&self.offer, &self.qr) {
                    ui.add_space(6.0);
                    draw_qr(ui, *width, dark);
                    ui.horizontal(|ui| {
                        ui.weak("This desktop:");
                        ui.monospace(fingerprint_text(&offer.fingerprint));
                    });
                    ui.weak(format!("Folder in the bucket: {}", offer.prefix));
                    if ui
                        .small_button("Copy the code as text")
                        .on_hover_text("For a phone that cannot scan; treat it like a password")
                        .clicked()
                    {
                        ui.ctx().copy_text(offer.to_uri());
                    }
                    if self.polling {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("Looking for phones…");
                        });
                    }
                }
                let mut action = None;
                for (i, req) in self.requests.iter().enumerate() {
                    ui.separator();
                    ui.label(RichText::new("A phone answered the code").strong());
                    ui.label(
                        "Trust it only if the phone shows exactly this fingerprint for itself:",
                    );
                    ui.monospace(req.phone.fingerprint());
                    ui.horizontal(|ui| {
                        ui.label("Name");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.names[i])
                                .hint_text("Phone")
                                .desired_width(160.0),
                        );
                        if ui.button("Trust this phone").clicked() {
                            action = Some((i, true));
                        }
                        if ui.button("Reject").clicked() {
                            action = Some((i, false));
                        }
                    });
                }
                match action {
                    Some((i, true)) => self.accept(ctx, i),
                    Some((i, false)) => self.reject(ctx, i),
                    None => {}
                }
            });

        if !self.peers.is_empty() {
            egui::CollapsingHeader::new(RichText::new("Paired").strong())
                .default_open(true)
                .show(ui, |ui| {
                    ui.weak(
                        "Paired phones get the pending questions, the open conversations and \
                         your drafts, and what you do with them on a phone comes back here.",
                    );
                    for p in &self.peers {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&p.name).strong());
                            ui.weak(format!("paired {}", p.paired_at));
                        });
                        ui.monospace(&p.fingerprint);
                        match sync.report(&p.fingerprint) {
                            Some((t, r)) => match &r.error {
                                Some(e) => {
                                    ui.colored_label(
                                        ui.visuals().error_fg_color,
                                        format!("Last sync {}: failed: {e}", ago(t)),
                                    );
                                }
                                None => {
                                    ui.weak(format!("Last sync {}: {}", ago(t), r.summary()));
                                }
                            },
                            None => {
                                ui.weak("Not synced yet");
                            }
                        }
                    }
                    sync.status_ui(ui);
                });
        }

        if let Some((msg, err)) = &self.status {
            ui.separator();
            if *err {
                ui.colored_label(ui.visuals().error_fg_color, msg);
            } else {
                ui.label(msg);
            }
        }
        if self.busy {
            ui.spinner();
        }
    }
}

fn fingerprint_text(fp: &[u8; 32]) -> String {
    use base64::Engine;
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(fp)
    )
}

/// Draw the QR code: black modules on white, with the quiet zone.
fn draw_qr(ui: &mut egui::Ui, width: usize, dark: &[bool]) {
    let quiet = 4;
    let cells = width + 2 * quiet;
    let module = (280.0 / cells as f32).floor().max(2.0);
    let size = module * cells as f32;
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::WHITE);
    for y in 0..width {
        for x in 0..width {
            if dark[y * width + x] {
                let min = rect.min + vec2((x + quiet) as f32 * module, (y + quiet) as f32 * module);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, vec2(module, module)),
                    0.0,
                    Color32::BLACK,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PhoneSync fed passes by hand instead of by its thread.
    fn fed(passes: Vec<Pass>) -> PhoneSync {
        let (wake, _) = channel();
        let (tx, rx) = channel();
        for p in passes {
            tx.send(p).unwrap();
        }
        PhoneSync {
            wake,
            rx,
            last: None,
            log: Vec::new(),
            failures: HashMap::new(),
            running: false,
        }
    }

    fn report() -> PeerReport {
        PeerReport {
            name: "Phone".into(),
            fingerprint: "SHA256:abc".into(),
            ..PeerReport::default()
        }
    }

    #[test]
    fn the_log_keeps_what_syncs_did_and_each_new_failure_once() {
        let did = PeerReport {
            applied: vec!["q9 answered: Yes".into()],
            sent: vec!["question:q9".into()],
            ..report()
        };
        let offline = PeerReport {
            error: Some("offline".into()),
            ..report()
        };
        let mut sync = fed(vec![
            Ok(vec![report()]),
            Ok(vec![did]),
            Ok(vec![offline.clone()]),
            Ok(vec![offline.clone()]),
            Err("no bucket".into()),
            Err("no bucket".into()),
        ]);
        assert!(sync.drain(), "a pass applied something");
        let lines: Vec<&str> = sync.log.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(
            lines,
            [
                "Phone: applied q9 answered: Yes; sent question:q9",
                "Phone: failed: offline",
                "Sync failed: no bucket",
            ]
        );
        assert_eq!(sync.failure().as_deref(), Some("no bucket"));
        // Fixed: no failure shown; a later failure is logged again.
        let mut sync = fed(vec![Ok(vec![offline.clone()]), Ok(vec![report()])]);
        assert!(!sync.drain());
        assert_eq!(sync.failure(), None);
        assert!(sync.report("SHA256:abc").is_some());
        let mut sync = fed(vec![Ok(vec![offline])]);
        sync.drain();
        assert_eq!(sync.failure().as_deref(), Some("Phone: offline"));
    }

    /// The pairing window with a paired phone and its sync, drawn without
    /// a window.
    #[test]
    fn the_window_shows_each_phones_sync() {
        let ctx = egui::Context::default();
        let mut window = PairingWindow {
            open: true,
            loaded: true,
            peers: vec![Peer {
                name: "Phone".into(),
                public_key: String::new(),
                fingerprint: "SHA256:abc".into(),
                prefix: "ghvisualize/0011".into(),
                paired_at: "2026-12-22T10:00:00Z".into(),
            }],
            ..PairingWindow::default()
        };
        let mut sync = fed(vec![Ok(vec![PeerReport {
            sent: vec!["question:q9".into()],
            ..report()
        }])]);
        sync.drain();
        for frame in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                time: Some(frame as f64),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                window.show(ui.ctx(), &mut sync);
            });
            out.textures_delta.clear();
        }
        assert!(window.open);
        assert_eq!(sync.log.len(), 1);
    }
}
