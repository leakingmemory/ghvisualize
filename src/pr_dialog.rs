// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Window listing the open pull requests of one repository.

use std::time::SystemTime;

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};

use crate::merge::{MergeOp, MergeSettings, Readiness, readiness};
use crate::merge_dialog::{MergeModal, ModalKind, ModalOutcome, StackNotes};
use crate::model::{AuthorKind, PullRequest, PullRequestList, RepoEntry, parse_utc_timestamp};
use crate::stack::{self, StackContext, StackInfo};

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const YELLOW: Color32 = Color32::from_rgb(200, 180, 40);
const GREEN: Color32 = Color32::from_rgb(60, 170, 80);

/// Whose pull requests the window shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AuthorFilter {
    #[default]
    All,
    /// Other people's: not the signed-in user's and not bots'.
    Others,
    Mine,
    Bots,
}

impl AuthorFilter {
    const ALL: [AuthorFilter; 4] = [
        AuthorFilter::All,
        AuthorFilter::Others,
        AuthorFilter::Mine,
        AuthorFilter::Bots,
    ];

    fn label(self) -> &'static str {
        match self {
            AuthorFilter::All => "Everyone",
            AuthorFilter::Others => "Other people",
            AuthorFilter::Mine => "Mine",
            AuthorFilter::Bots => "Bots",
        }
    }

    fn matches(self, kind: AuthorKind) -> bool {
        match self {
            AuthorFilter::All => true,
            AuthorFilter::Others => kind == AuthorKind::Other,
            AuthorFilter::Mine => kind == AuthorKind::Viewer,
            AuthorFilter::Bots => kind == AuthorKind::Bot,
        }
    }
}

pub struct PrDialog {
    pub repo: RepoEntry,
    pub open: bool,
    /// None until the first fetch finishes.
    prs: Option<Result<Vec<PullRequest>, String>>,
    /// Error of the last refresh when an earlier list is still shown.
    refresh_error: Option<String>,
    pub loading: bool,
    /// `prs` holds the first pages of a load that is still running.
    partial: bool,
    fetched_at: Option<SystemTime>,
    filter: String,
    pub authors: AuthorFilter,
    hide_drafts: bool,
    /// Stack position of each PR in `prs`.
    stacks: Vec<StackInfo>,
    /// Show stacked PRs under the PR they are based on.
    group_stacks: bool,
    stacks_only: bool,
    /// The repository's merge settings and the viewer's access.
    merge: MergeSettings,
    /// Open merge / auto-merge / update-branch confirmation.
    modal: Option<MergeModal>,
    /// A merge operation is running.
    op_running: bool,
    /// Result of the last merge operation.
    op_message: Option<Result<String, String>>,
}

/// What the dialog asks the app to do after drawing.
pub enum DialogAction {
    None,
    Refresh,
    /// Show the diff of this pull request (with its stack, if it is stacked).
    OpenDiff(PullRequest, Option<StackContext>),
    /// Merge, enable or cancel auto-merge, or update a branch on GitHub.
    RunOp(MergeOp),
}

/// What was clicked in a table row.
enum RowClick {
    Diff(usize),
    Confirm(usize, ModalKind),
    CancelAutoMerge(usize),
}

impl PrDialog {
    pub fn new(repo: RepoEntry) -> Self {
        Self {
            repo,
            open: true,
            prs: None,
            refresh_error: None,
            loading: false,
            partial: false,
            fetched_at: None,
            filter: String::new(),
            authors: AuthorFilter::All,
            hide_drafts: false,
            stacks: Vec::new(),
            group_stacks: true,
            stacks_only: false,
            merge: MergeSettings::default(),
            modal: None,
            op_running: false,
            op_message: None,
        }
    }

    /// A merge operation finished. On success the caller refreshes the list.
    pub fn op_finished(&mut self, result: Result<String, String>) {
        self.op_running = false;
        match (&mut self.modal, result) {
            (Some(m), Err(e)) => {
                m.busy = false;
                m.error = Some(e);
            }
            (_, result) => {
                self.modal = None;
                self.op_message = Some(result);
            }
        }
    }

    /// Show the pull requests loaded so far; more pages are on the way.
    pub fn set_partial(&mut self, list: PullRequestList) {
        // On a refresh, keep the complete old list until the new one is done.
        if matches!(self.prs, None | Some(Err(_))) || self.partial {
            self.stacks = stack::compute(&list.prs);
            self.merge = list.merge;
            self.prs = Some(Ok(list.prs));
            self.partial = true;
        }
    }

    pub fn set_result(&mut self, result: Result<PullRequestList, String>) {
        self.partial = false;
        self.loading = false;
        self.fetched_at = Some(SystemTime::now());
        match result {
            Ok(list) => {
                self.stacks = stack::compute(&list.prs);
                self.merge = list.merge;
                self.prs = Some(Ok(list.prs));
                self.refresh_error = None;
            }
            // A failed refresh keeps the list it already has and shows the error above it.
            Err(e) if matches!(self.prs, Some(Ok(_))) => self.refresh_error = Some(e),
            Err(e) => self.prs = Some(Err(e)),
        }
    }

    fn matches(&self, pr: &PullRequest, stack: &StackInfo) -> bool {
        if self.hide_drafts && pr.is_draft {
            return false;
        }
        if !self.authors.matches(pr.author_kind) {
            return false;
        }
        if self.stacks_only && !stack.is_stacked() {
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
                    egui::ComboBox::from_id_salt(("authors", &key))
                        .selected_text(self.authors.label())
                        .show_ui(ui, |ui| {
                            for a in AuthorFilter::ALL {
                                ui.selectable_value(&mut self.authors, a, a.label());
                            }
                        })
                        .response
                        .on_hover_text("Whose pull requests to show");
                    ui.checkbox(&mut self.hide_drafts, "Hide drafts");
                    ui.checkbox(&mut self.group_stacks, "Group stacks")
                        .on_hover_text(
                            "Show pull requests based on another pull request's branch below it",
                        );
                    ui.checkbox(&mut self.stacks_only, "Stacks only");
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
                if self.op_running && self.modal.is_none() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Working…");
                    });
                }
                let mut dismiss = false;
                if let Some(msg) = &self.op_message {
                    ui.horizontal(|ui| {
                        match msg {
                            Ok(m) => ui.colored_label(GREEN, m),
                            Err(e) => ui.colored_label(RED, e),
                        };
                        dismiss = ui.small_button("✕").clicked();
                    });
                }
                if dismiss {
                    self.op_message = None;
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
                        let order: Vec<usize> = if self.group_stacks {
                            stack::grouped_order(&self.stacks)
                        } else {
                            (0..prs.len()).collect()
                        };
                        let shown: Vec<usize> = order
                            .into_iter()
                            .filter(|&i| self.matches(&prs[i], &self.stacks[i]))
                            .collect();
                        let stacked = self.stacks.iter().filter(|s| s.is_stacked()).count();
                        ui.horizontal(|ui| {
                            ui.weak(format!(
                                "{} open, {} shown, {} in stacks; most recently updated first",
                                prs.len(),
                                shown.len(),
                                stacked
                            ));
                            if self.partial {
                                ui.spinner();
                                ui.weak("loading more…");
                            }
                        });
                        let table = PrTable {
                            prs,
                            stacks: &self.stacks,
                            rows: &shown,
                            indent: self.group_stacks,
                            merge: &self.merge,
                            busy: self.op_running,
                        };
                        match table.show(ui, &key) {
                            None => {}
                            Some(RowClick::Diff(i)) => {
                                action = DialogAction::OpenDiff(
                                    prs[i].clone(),
                                    stack::context(prs, &self.stacks, i),
                                );
                            }
                            Some(RowClick::Confirm(i, kind)) => {
                                let (waiting, warning) = match readiness(&prs[i]) {
                                    Readiness::Waiting { reasons } => (reasons, None),
                                    Readiness::Behind => {
                                        (vec!["the branch to be updated".to_string()], None)
                                    }
                                    Readiness::Ready { warning } => (Vec::new(), warning),
                                    _ => (Vec::new(), None),
                                };
                                let st = &self.stacks[i];
                                let notes = StackNotes {
                                    parent: st.parent.map(|p| prs[p].number),
                                    root_base: st.parent.map(|_| prs[st.root].base_ref.clone()),
                                    children: st.children.iter().map(|&c| prs[c].number).collect(),
                                };
                                self.modal = Some(MergeModal::new(
                                    prs[i].clone(),
                                    kind,
                                    &self.merge,
                                    waiting,
                                    warning,
                                    notes,
                                ));
                            }
                            Some(RowClick::CancelAutoMerge(i)) => {
                                self.op_running = true;
                                self.op_message = None;
                                action = DialogAction::RunOp(MergeOp::DisableAutoMerge {
                                    number: prs[i].number,
                                    pr_id: prs[i].id.clone(),
                                });
                            }
                        }
                    }
                }
            });
        self.open = open;

        if let Some(modal) = &mut self.modal {
            match modal.show(ctx, egui::Id::unique(("merge-modal", &key))) {
                ModalOutcome::None => {}
                ModalOutcome::Close => self.modal = None,
                ModalOutcome::Confirm(op) => {
                    modal.busy = true;
                    modal.error = None;
                    self.op_running = true;
                    self.op_message = None;
                    action = DialogAction::RunOp(op);
                }
            }
        }
        action
    }
}

struct PrTable<'a> {
    prs: &'a [PullRequest],
    stacks: &'a [StackInfo],
    /// Indices into `prs`, in display order.
    rows: &'a [usize],
    /// Indent stacked PRs by their depth.
    indent: bool,
    merge: &'a MergeSettings,
    /// A merge operation is running: no new ones.
    busy: bool,
}

impl PrTable<'_> {
    /// Draws the table; returns what was clicked.
    fn show(&self, ui: &mut egui::Ui, key: &str) -> Option<RowClick> {
        let (prs, stacks) = (self.prs, self.stacks);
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
        .column(Column::initial(90.0).clip(true))
        .column(Column::initial(110.0).clip(true))
        .column(Column::initial(170.0).clip(true))
        .column(Column::initial(80.0))
        .column(Column::initial(190.0).clip(true))
        .column(Column::initial(160.0).clip(true))
        .column(Column::initial(110.0))
        .column(Column::remainder().at_least(70.0))
        .header(22.0, |mut h| {
            for (title, tip) in [
                ("#", "Click to open the pull request on GitHub"),
                ("Title", "Click to show the diff; labels follow the title"),
                (
                    "Stack",
                    "\"on #N\": based on pull request #N's branch; \"base of N\": N pull requests build on this one",
                ),
                ("Author", ""),
                ("Review", "Review decision and requested reviewers"),
                ("Checks", "Combined CI status of the latest commit"),
                (
                    "Merge",
                    "Merge now, or let GitHub auto-merge once reviews and checks pass; otherwise what blocks it",
                ),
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
            body.rows(24.0, self.rows.len(), |mut row| {
                let i = self.rows[row.index()];
                let pr = &prs[i];
                let st = &stacks[i];
                row.col(|ui| {
                    ui.hyperlink_to(format!("#{}", pr.number), &pr.url);
                });
                row.col(|ui| {
                    if self.indent && st.depth > 0 {
                        ui.add_space(16.0 * (st.depth - 1) as f32);
                        ui.weak("↳");
                    }
                    let mut title = RichText::new(&pr.title);
                    if pr.is_draft {
                        title = title.weak();
                    }
                    if ui.link(title).on_hover_text("Show the diff").clicked() {
                        clicked = Some(RowClick::Diff(i));
                    }
                    for (name, color) in &pr.labels {
                        label_chip(ui, name, color);
                    }
                });
                row.col(|ui| self.stack_cell(ui, i));
                row.col(|ui| {
                    ui.label(&pr.author);
                });
                row.col(|ui| review_cell(ui, pr));
                row.col(|ui| checks_cell(ui, pr));
                row.col(|ui| {
                    if let Some(c) = self.merge_cell(ui, i) {
                        clicked = Some(c);
                    }
                });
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

    fn merge_cell(&self, ui: &mut egui::Ui, i: usize) -> Option<RowClick> {
        let pr = &self.prs[i];
        let can = self.merge.can_merge() && !self.busy;
        let no_access = if self.merge.can_merge() {
            ""
        } else {
            "\nYou need write access to merge."
        };
        let auto = self.merge.auto_merge_allowed;
        let mut click = None;
        match readiness(pr) {
            Readiness::Ready { warning } => {
                let mut b = egui::Button::new("Merge…").small();
                if warning.is_some() {
                    b = b.fill(ORANGE.gamma_multiply(0.35));
                }
                let r = ui.add_enabled(can, b);
                let tip = match &warning {
                    Some(w) => format!("Ready to merge, but {w}.{no_access}"),
                    None => format!("Ready to merge.{no_access}"),
                };
                if r.on_hover_text(tip).clicked() {
                    click = Some(RowClick::Confirm(i, ModalKind::Merge));
                }
            }
            Readiness::Waiting { reasons } => {
                ui.colored_label(YELLOW, format!("⏳ {}", reasons[0]))
                    .on_hover_text(format!("Not mergeable yet: {}.", reasons.join(", ")));
                if auto
                    && ui
                        .add_enabled(can, egui::Button::new("Auto-merge…").small())
                        .on_hover_text(format!(
                            "Let GitHub merge it once nothing blocks it any more.{no_access}"
                        ))
                        .clicked()
                {
                    click = Some(RowClick::Confirm(i, ModalKind::AutoMerge));
                }
            }
            Readiness::Behind => {
                ui.colored_label(ORANGE, "behind").on_hover_text(format!(
                    "{} has moved on; the branch must be updated first.",
                    pr.base_ref
                ));
                if pr.can_update_branch
                    && ui
                        .add_enabled(!self.busy, egui::Button::new("Update").small())
                        .on_hover_text(format!("Merge {} into {}", pr.base_ref, pr.head_ref))
                        .clicked()
                {
                    click = Some(RowClick::Confirm(i, ModalKind::UpdateBranch));
                }
                if auto
                    && ui
                        .add_enabled(can, egui::Button::new("Auto-merge…").small())
                        .clicked()
                {
                    click = Some(RowClick::Confirm(i, ModalKind::AutoMerge));
                }
            }
            Readiness::AutoMergeEnabled(a) => {
                let method = a.method.map(|m| m.rest_name()).unwrap_or("auto");
                ui.colored_label(GREEN, format!("⏳ auto ({method})"))
                    .on_hover_text(format!(
                        "Auto-merge enabled by {}; GitHub merges it once nothing blocks it.",
                        a.enabled_by
                    ));
                if ui
                    .add_enabled(can, egui::Button::new("Cancel").small())
                    .on_hover_text("Disable auto-merge")
                    .clicked()
                {
                    click = Some(RowClick::CancelAutoMerge(i));
                }
            }
            Readiness::Blocked { reason } => {
                let color = if reason == "draft" { YELLOW } else { RED };
                ui.colored_label(color, format!("⚠ {reason}"))
                    .on_hover_text("Needs to be resolved before it can be merged.");
            }
            Readiness::Unknown => {
                ui.weak("checking…").on_hover_text(
                    "GitHub is still working out whether this can be merged; refresh in a moment.",
                );
            }
        }
        click
    }

    fn stack_cell(&self, ui: &mut egui::Ui, i: usize) {
        let (prs, st) = (self.prs, &self.stacks[i]);
        if !st.is_stacked() {
            ui.weak("—");
            return;
        }
        let r = match st.parent {
            Some(p) => ui.label(format!("on #{}", prs[p].number)),
            None => ui.label(format!("base of {}", st.children.len())),
        };
        // The chain from the target branch up to this PR, then what builds on it.
        let chain = stack::chain(self.stacks, i);
        let mut tip = format!("{}", prs[st.root].base_ref);
        for c in chain {
            tip.push_str(&format!(" ← #{}", prs[c].number));
        }
        tip.push_str(&format!(
            "\nStack of {} pull requests; merge from the bottom up.",
            stack::stack_size(self.stacks, i)
        ));
        if !st.children.is_empty() {
            let kids: Vec<String> = st
                .children
                .iter()
                .map(|&c| format!("#{}", prs[c].number))
                .collect();
            tip.push_str(&format!("\nBased on this one: {}", kids.join(", ")));
        }
        r.on_hover_text(tip);
    }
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
pub(crate) fn since(ts: &str, now: i64) -> String {
    match parse_utc_timestamp(ts) {
        Some(t) => age((now - t).max(0) as u64),
        None => ts.to_string(),
    }
}

fn ago(t: SystemTime) -> String {
    age(t.elapsed().unwrap_or_default().as_secs())
}

pub(crate) fn age(s: u64) -> String {
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86399 => format!("{}h ago", s / 3600),
        86400..=2_591_999 => format!("{}d ago", s / 86400),
        2_592_000..=31_535_999 => format!("{}mo ago", s / 2_592_000),
        _ => format!("{}y ago", s / 31_536_000),
    }
}
