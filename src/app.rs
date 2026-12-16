use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::backend;
use crate::config::Config;
use crate::model::*;

enum Msg {
    Status(String, RepoStatus),
    Added(Result<RepoEntry, String>),
}

pub struct App {
    config: Config,
    statuses: HashMap<String, RepoStatus>,
    in_flight: HashSet<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    add_input: String,
    adding: bool,
    message: Option<(String, bool)>, // (text, is_error)
    last_refresh: Option<Instant>,
    pending_remove: Option<String>,
}

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const YELLOW: Color32 = Color32::from_rgb(200, 180, 40);
const GREEN: Color32 = Color32::from_rgb(60, 170, 80);

impl App {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = channel();
        let mut app = Self {
            config: Config::load(),
            statuses: HashMap::new(),
            in_flight: HashSet::new(),
            tx,
            rx,
            add_input: String::new(),
            adding: false,
            message: None,
            last_refresh: None,
            pending_remove: None,
        };
        app.refresh_all(&_cc.egui_ctx);
        app
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save() {
            self.message = Some((format!("Failed to save config: {e}"), true));
        }
    }

    fn refresh(&mut self, repo: &RepoEntry, ctx: &egui::Context) {
        let key = repo.key();
        if !self.in_flight.insert(key.clone()) {
            return;
        }
        let tx = self.tx.clone();
        let repo = repo.clone();
        let git_fetch = self.config.git_fetch;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let status = backend::fetch_status(&repo, git_fetch);
            let _ = tx.send(Msg::Status(key, status));
            ctx.request_repaint();
        });
    }

    fn refresh_all(&mut self, ctx: &egui::Context) {
        self.last_refresh = Some(Instant::now());
        for repo in self.config.repos.clone() {
            self.refresh(&repo, ctx);
        }
    }

    fn start_add(&mut self, ctx: &egui::Context) {
        let input = self.add_input.trim().to_string();
        if input.is_empty() || self.adding {
            return;
        }
        self.adding = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = backend::resolve_input(&input).map_err(|e| format!("{input}: {e:#}"));
            let _ = tx.send(Msg::Added(r));
            ctx.request_repaint();
        });
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Status(key, status) => {
                    self.in_flight.remove(&key);
                    // Ignore results for repos that were removed meanwhile.
                    if self.config.repos.iter().any(|r| r.key() == key) {
                        self.statuses.insert(key, status);
                    }
                }
                Msg::Added(Ok(entry)) => {
                    self.adding = false;
                    if let Some(existing) = self.config.repos.iter_mut().find(|r| r.key() == entry.key()) {
                        // Allow attaching a local clone to an already-monitored repo.
                        if entry.local_path.is_some() {
                            existing.local_path = entry.local_path.clone();
                            self.message = Some((format!("Updated local path for {}", entry.display_name()), false));
                        } else {
                            self.message = Some((format!("{} is already monitored", entry.display_name()), true));
                        }
                    } else {
                        self.message = Some((format!("Added {}", entry.display_name()), false));
                        self.config.repos.push(entry.clone());
                    }
                    self.add_input.clear();
                    self.save();
                    self.refresh(&entry, ctx);
                }
                Msg::Added(Err(e)) => {
                    self.adding = false;
                    self.message = Some((e, true));
                }
            }
        }
    }

    fn remove(&mut self, key: &str) {
        self.config.repos.retain(|r| r.key() != key);
        self.statuses.remove(key);
        self.save();
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.label("Add repo:");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.add_input)
                    .hint_text("owner/repo, host/owner/repo, URL or path to local clone")
                    .desired_width(380.0),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add_enabled(!self.adding, egui::Button::new("Add")).clicked() || enter {
                self.start_add(&ctx);
            }
            if self.adding {
                ui.spinner();
            }
            ui.separator();
            if ui.button("⟳ Refresh all").clicked() {
                self.refresh_all(&ctx);
            }
            ui.label("Auto (min):");
            let mut changed = ui
                .add(egui::DragValue::new(&mut self.config.refresh_minutes).range(0..=1440))
                .on_hover_text("0 disables automatic refresh")
                .changed();
            changed |= ui
                .checkbox(&mut self.config.git_fetch, "git fetch")
                .on_hover_text("Run `git fetch` in local clones on refresh to update ahead/behind")
                .changed();
            if changed {
                self.save();
            }
            if !self.in_flight.is_empty() {
                ui.spinner();
                ui.label(format!("{} refreshing", self.in_flight.len()));
            }
        });
        if let Some((msg, is_err)) = &self.message {
            let mut dismiss = false;
            ui.horizontal(|ui| {
                let color = if *is_err { RED } else { GREEN };
                ui.colored_label(color, msg);
                dismiss = ui.small_button("✕").clicked();
            });
            if dismiss {
                self.message = None;
            }
        }
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let repos = self.config.repos.clone();
        let mut to_refresh = Vec::new();
        let mut to_remove = None;

        let headers = [
            ("Repository", ""),
            ("Issues", "Open issues (unassigned)"),
            ("Pull requests", "Open PRs: draft / approved / changes requested / awaiting review"),
            ("Dependabot", "Open Dependabot alerts by severity: C critical, H high, M medium, L low"),
            ("Code scanning", "Open code scanning alerts by severity"),
            ("Secrets", "Open secret scanning alerts"),
            ("Local clone", "Branch, uncommitted files, ahead/behind upstream"),
            ("Updated", ""),
            ("", ""),
        ];

        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(220.0).at_least(120.0).clip(true))
            .column(Column::initial(90.0))
            .column(Column::initial(190.0))
            .column(Column::initial(170.0))
            .column(Column::initial(170.0))
            .column(Column::initial(70.0))
            .column(Column::initial(200.0).clip(true))
            .column(Column::initial(80.0))
            .column(Column::remainder().at_least(90.0))
            .header(24.0, |mut header| {
                for (title, tip) in headers {
                    header.col(|ui| {
                        let r = ui.strong(title);
                        if !tip.is_empty() {
                            r.on_hover_text(tip);
                        }
                    });
                }
            })
            .body(|mut body| {
                for repo in &repos {
                    let key = repo.key();
                    let status = self.statuses.get(&key);
                    let loading = self.in_flight.contains(&key);
                    body.row(26.0, |mut row| {
                        row.col(|ui| {
                            let r = ui.hyperlink_to(repo.display_name(), repo.web_url(""));
                            if let Some(p) = &repo.local_path {
                                r.on_hover_text(format!("Local clone: {p}"));
                            }
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.issues), loading, |ui, i| {
                                count_link(ui, i.open, &repo.web_url("/issues"), None);
                                if i.unassigned > 0 {
                                    ui.weak(format!("({} unassigned)", i.unassigned));
                                }
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.prs), loading, |ui, p| {
                                count_link(ui, p.open, &repo.web_url("/pulls"), None);
                                if p.open > 0 {
                                    let txt = format!(
                                        "{}d · {}✔ · {}✘ · {}?",
                                        p.draft, p.approved, p.changes_requested, p.review_required
                                    );
                                    ui.weak(txt).on_hover_text(
                                        "draft · approved · changes requested · review required\n(from first 100 open PRs)",
                                    );
                                }
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.dependabot), loading, |ui, c| {
                                severity(ui, c, &repo.web_url("/security/dependabot"))
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.code_scanning), loading, |ui, c| {
                                severity(ui, c, &repo.web_url("/security/code-scanning"))
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.secret_scanning), loading, |ui, n| {
                                count_link(ui, *n, &repo.web_url("/security/secret-scanning"), Some(RED));
                            })
                        });
                        row.col(|ui| match status.and_then(|s| s.local.as_ref()) {
                            None if repo.local_path.is_none() => {
                                ui.weak("—");
                            }
                            None => {
                                if loading {
                                    ui.spinner();
                                }
                            }
                            Some(local) => section(ui, Some(local), false, |ui, l| {
                                ui.label(&l.branch);
                                if l.dirty_files > 0 {
                                    ui.colored_label(ORANGE, format!("✎{}", l.dirty_files))
                                        .on_hover_text("uncommitted/untracked files");
                                }
                                if l.ahead > 0 {
                                    ui.label(format!("↑{}", l.ahead)).on_hover_text("commits ahead of upstream");
                                }
                                if l.behind > 0 {
                                    ui.colored_label(YELLOW, format!("↓{}", l.behind))
                                        .on_hover_text("commits behind upstream");
                                }
                            }),
                        });
                        row.col(|ui| {
                            if loading {
                                ui.spinner();
                            } else if let Some(s) = status {
                                ui.weak(ago(s.fetched_at));
                            }
                        });
                        row.col(|ui| {
                            if ui.small_button("⟳").on_hover_text("Refresh").clicked() {
                                to_refresh.push(repo.clone());
                            }
                            if self.pending_remove.as_deref() == Some(key.as_str()) {
                                if ui.small_button(RichText::new("Remove?").color(RED)).clicked() {
                                    to_remove = Some(key.clone());
                                }
                                if ui.small_button("Cancel").clicked() {
                                    self.pending_remove = None;
                                }
                            } else if ui.small_button("🗑").on_hover_text("Stop monitoring").clicked() {
                                self.pending_remove = Some(key.clone());
                            }
                        });
                    });
                }
            });

        for r in to_refresh {
            self.refresh(&r, &ctx);
        }
        if let Some(k) = to_remove {
            self.pending_remove = None;
            self.remove(&k);
        }
    }
}

/// Render a section value, an error marker, or a spinner while loading.
fn section<T>(ui: &mut egui::Ui, v: Option<&Section<T>>, loading: bool, f: impl FnOnce(&mut egui::Ui, &T)) {
    match v {
        None if loading => {
            ui.spinner();
        }
        None => {
            ui.weak("—");
        }
        Some(Ok(t)) => f(ui, t),
        Some(Err(e)) => {
            ui.weak("n/a").on_hover_text(e);
        }
    }
}

fn count_link(ui: &mut egui::Ui, n: u32, url: &str, nonzero_color: Option<Color32>) {
    let mut text = RichText::new(n.to_string()).strong();
    if n == 0 {
        text = text.color(GREEN);
    } else if let Some(c) = nonzero_color {
        text = text.color(c);
    }
    if ui.link(text).on_hover_text(url).clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
}

fn severity(ui: &mut egui::Ui, c: &SeverityCounts, url: &str) {
    if c.total() == 0 {
        count_link(ui, 0, url, None);
        return;
    }
    let mut parts: Vec<(String, Color32)> = Vec::new();
    for (label, n, color) in [
        ("C", c.critical, RED),
        ("H", c.high, ORANGE),
        ("M", c.medium, YELLOW),
        ("L", c.low, ui.visuals().text_color()),
        ("?", c.unknown, ui.visuals().weak_text_color()),
    ] {
        if n > 0 {
            parts.push((format!("{n}{label}"), color));
        }
    }
    let worst = parts.first().map(|p| p.1).unwrap_or(GREEN);
    count_link(ui, c.total(), url, Some(worst));
    for (t, color) in parts {
        ui.label(RichText::new(t).color(color).small());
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

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.handle_messages(ctx);

        if self.config.refresh_minutes > 0 {
            let interval = Duration::from_secs(self.config.refresh_minutes as u64 * 60);
            match self.last_refresh {
                Some(t) if t.elapsed() < interval => {
                    ctx.request_repaint_after(interval - t.elapsed());
                }
                _ => self.refresh_all(ctx),
            }
        }
        // Keep the "updated x ago" column fresh.
        ctx.request_repaint_after(Duration::from_secs(30));

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            if self.config.repos.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.weak("No repositories monitored yet. Add one above.");
                });
            } else {
                egui::ScrollArea::horizontal().show(ui, |ui| self.table(ui));
            }
        });
    }
}
