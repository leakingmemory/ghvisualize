//! Window listing the open pull requests of one repository.

use std::time::SystemTime;

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::model::{PullRequest, RepoEntry, parse_utc_timestamp};

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const YELLOW: Color32 = Color32::from_rgb(200, 180, 40);
const GREEN: Color32 = Color32::from_rgb(60, 170, 80);

pub struct PrDialog {
    pub repo: RepoEntry,
    pub open: bool,
    /// None until the first fetch finishes.
    prs: Option<Result<Vec<PullRequest>, String>>,
    /// Error of the last refresh when an earlier list is still shown.
    refresh_error: Option<String>,
    pub loading: bool,
    fetched_at: Option<SystemTime>,
    filter: String,
    hide_drafts: bool,
}

/// What the dialog asks the app to do after drawing.
pub enum DialogAction {
    None,
    Refresh,
    /// Show the diff of this pull request.
    OpenDiff(PullRequest),
}

impl PrDialog {
    pub fn new(repo: RepoEntry) -> Self {
        Self {
            repo,
            open: true,
            prs: None,
            refresh_error: None,
            loading: false,
            fetched_at: None,
            filter: String::new(),
            hide_drafts: false,
        }
    }

    pub fn set_result(&mut self, result: Result<Vec<PullRequest>, String>) {
        self.loading = false;
        self.fetched_at = Some(SystemTime::now());
        match result {
            Ok(prs) => {
                self.prs = Some(Ok(prs));
                self.refresh_error = None;
            }
            // A failed refresh keeps the list it already has and shows the error above it.
            Err(e) if matches!(self.prs, Some(Ok(_))) => self.refresh_error = Some(e),
            Err(e) => self.prs = Some(Err(e)),
        }
    }

    fn matches(&self, pr: &PullRequest) -> bool {
        if self.hide_drafts && pr.is_draft {
            return false;
        }
        let f = self.filter.trim().to_lowercase();
        if f.is_empty() {
            return true;
        }
        pr.title.to_lowercase().contains(&f)
            || pr.author.to_lowercase().contains(&f)
            || pr.head_ref.to_lowercase().contains(&f)
            || pr.number.to_string() == f.trim_start_matches('#')
            || pr.labels.iter().any(|(l, _)| l.to_lowercase().contains(&f))
    }

    pub fn show(&mut self, ctx: &egui::Context) -> DialogAction {
        let mut action = DialogAction::None;
        let mut open = self.open;
        let key = self.repo.key().to_string();
        egui::Window::new(format!("Pull requests — {}", self.repo.display_name()))
            .id(egui::Id::unique(("pull-requests", &key)))
            .open(&mut open)
            .default_size([1100.0, 520.0])
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Filter:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("title, author, branch, label or #number")
                            .desired_width(260.0),
                    );
                    ui.checkbox(&mut self.hide_drafts, "Hide drafts");
                    if ui
                        .add_enabled(!self.loading, egui::Button::new("⟳ Refresh"))
                        .clicked()
                    {
                        action = DialogAction::Refresh;
                    }
                    if self.loading {
                        ui.spinner();
                    } else if let Some(t) = self.fetched_at {
                        ui.weak(format!("updated {}", ago(t)));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.hyperlink_to("Open on GitHub", self.repo.web_url("/pulls"));
                    });
                });
                ui.separator();
                if let Some(e) = &self.refresh_error {
                    ui.colored_label(RED, format!("Refresh failed: {e}"));
                }

                match &self.prs {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Loading pull requests…");
                        });
                    }
                    Some(Err(e)) => {
                        ui.colored_label(RED, format!("Could not load pull requests: {e}"));
                    }
                    Some(Ok(prs)) => {
                        let shown: Vec<&PullRequest> =
                            prs.iter().filter(|p| self.matches(p)).collect();
                        ui.weak(format!(
                            "{} open, {} shown, most recently updated first",
                            prs.len(),
                            shown.len()
                        ));
                        if let Some(pr) = pr_table(ui, &key, &shown) {
                            action = DialogAction::OpenDiff(pr);
                        }
                    }
                }
            });
        self.open = open;
        action
    }
}

/// Draws the table; returns the pull request whose title was clicked.
fn pr_table(ui: &mut egui::Ui, key: &str, prs: &[&PullRequest]) -> Option<PullRequest> {
    let mut clicked = None;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    TableBuilder::new(ui)
        .id_salt(("pr-table", key))
        .striped(true)
        .resizable(true)
        .auto_shrink([false, false])
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::initial(60.0))
        .column(Column::initial(380.0).at_least(150.0).clip(true))
        .column(Column::initial(110.0).clip(true))
        .column(Column::initial(170.0).clip(true))
        .column(Column::initial(80.0))
        .column(Column::initial(160.0).clip(true))
        .column(Column::initial(110.0))
        .column(Column::remainder().at_least(70.0))
        .header(22.0, |mut h| {
            for (title, tip) in [
                ("#", "Click to open the pull request on GitHub"),
                ("Title", "Click to show the diff; labels follow the title"),
                ("Author", ""),
                ("Review", "Review decision and requested reviewers"),
                ("Checks", "Combined CI status of the latest commit"),
                ("Branch", "head → base"),
                ("Size", "Lines added / removed, files changed"),
                ("Updated", ""),
            ] {
                h.col(|ui| {
                    let r = ui.strong(title);
                    if !tip.is_empty() {
                        r.on_hover_text(tip);
                    }
                });
            }
        })
        .body(|body| {
            body.rows(24.0, prs.len(), |mut row| {
                let pr = prs[row.index()];
                row.col(|ui| {
                    ui.hyperlink_to(format!("#{}", pr.number), &pr.url);
                });
                row.col(|ui| {
                    let mut title = RichText::new(&pr.title);
                    if pr.is_draft {
                        title = title.weak();
                    }
                    if ui.link(title).on_hover_text("Show the diff").clicked() {
                        clicked = Some(pr.clone());
                    }
                    for (name, color) in &pr.labels {
                        label_chip(ui, name, color);
                    }
                });
                row.col(|ui| {
                    ui.label(&pr.author);
                });
                row.col(|ui| review_cell(ui, pr));
                row.col(|ui| checks_cell(ui, pr));
                row.col(|ui| {
                    ui.label(&pr.head_ref).on_hover_text(format!(
                        "{} → {}\nopened {}",
                        pr.head_ref,
                        pr.base_ref,
                        since(&pr.created_at, now)
                    ));
                    if pr.mergeable == "CONFLICTING" {
                        ui.colored_label(RED, "⚠")
                            .on_hover_text("Has merge conflicts");
                    }
                });
                row.col(|ui| {
                    ui.colored_label(GREEN, format!("+{}", pr.additions));
                    ui.colored_label(RED, format!("−{}", pr.deletions));
                    ui.weak(format!("{}f", pr.changed_files))
                        .on_hover_text(format!("{} files changed", pr.changed_files));
                });
                row.col(|ui| {
                    ui.weak(since(&pr.updated_at, now));
                    if pr.comments > 0 {
                        ui.weak(format!("💬{}", pr.comments))
                            .on_hover_text(format!("{} comments", pr.comments));
                    }
                });
            });
        });
    clicked
}

fn review_cell(ui: &mut egui::Ui, pr: &PullRequest) {
    if pr.is_draft {
        ui.weak("draft");
    } else {
        match pr.review_decision.as_deref() {
            Some("APPROVED") => {
                ui.colored_label(GREEN, "✔ approved");
            }
            Some("CHANGES_REQUESTED") => {
                ui.colored_label(RED, "✘ changes");
            }
            Some("REVIEW_REQUIRED") => {
                ui.colored_label(YELLOW, "needs review");
            }
            _ => {
                ui.weak("—");
            }
        }
    }
    if !pr.requested_reviewers.is_empty() {
        ui.weak(format!("→{}", pr.requested_reviewers.len()))
            .on_hover_text(format!(
                "Review requested from: {}",
                pr.requested_reviewers.join(", ")
            ));
    }
}

fn checks_cell(ui: &mut egui::Ui, pr: &PullRequest) {
    match pr.checks.as_deref() {
        Some("SUCCESS") => ui.colored_label(GREEN, "✔ pass"),
        Some("FAILURE") | Some("ERROR") => ui.colored_label(RED, "✘ fail"),
        Some("PENDING") | Some("EXPECTED") => ui.colored_label(ORANGE, "● running"),
        Some(other) => ui.weak(other.to_lowercase()),
        None => ui.weak("—"),
    };
}

/// A small coloured label tag, using the label's GitHub colour.
fn label_chip(ui: &mut egui::Ui, name: &str, hex: &str) {
    let bg = Color32::from_hex(&format!("#{hex}")).unwrap_or(Color32::GRAY);
    // Pick black or white text for contrast with the label colour.
    let luma = 0.299 * bg.r() as f32 + 0.587 * bg.g() as f32 + 0.114 * bg.b() as f32;
    let fg = if luma > 150.0 {
        Color32::BLACK
    } else {
        Color32::WHITE
    };
    egui::Frame::new()
        .fill(bg)
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(5, 0))
        .show(ui, |ui| {
            ui.label(RichText::new(name).small().color(fg));
        });
}

/// "3h ago"-style age of an API timestamp relative to `now` (Unix seconds).
fn since(ts: &str, now: i64) -> String {
    match parse_utc_timestamp(ts) {
        Some(t) => age((now - t).max(0) as u64),
        None => ts.to_string(),
    }
}

fn ago(t: SystemTime) -> String {
    age(t.elapsed().unwrap_or_default().as_secs())
}

fn age(s: u64) -> String {
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86399 => format!("{}h ago", s / 3600),
        86400..=2_591_999 => format!("{}d ago", s / 86400),
        2_592_000..=31_535_999 => format!("{}mo ago", s / 2_592_000),
        _ => format!("{}y ago", s / 31_536_000),
    }
}
