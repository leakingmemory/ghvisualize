// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Tasks in the main window: questions from agents, and agent review drafts
//! that wait for the reviewer's decision, to be dealt with right there.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, RichText};

use crate::agent::{self, ItemKind, ItemStatus, VerdictKind};
use crate::conversation_ui::{ConversationAction, ConversationTasks};
use crate::model::RepoEntry;
use crate::question_ui::{QuestionAction, QuestionTasks};

const GREEN: Color32 = Color32::from_rgb(60, 170, 80);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const RED: Color32 = Color32::from_rgb(220, 60, 60);
const TEAL: Color32 = Color32::from_rgb(40, 165, 165);

/// How often the drafts directory is looked at.
const SCAN_EVERY: Duration = Duration::from_secs(2);
/// How often GitHub is asked whether a task's pull request was reviewed,
/// merged or closed outside ghvisualize.
const CHECK_EVERY: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct Task {
    pub repo: RepoEntry,
    /// The repository is in the monitored list (so its clone is known).
    pub monitored: bool,
    pub number: u64,
    pub title: String,
    pub verdict: Option<VerdictKind>,
    pub to_post: usize,
    pub left_out: usize,
    pub notes: usize,
    pub updated_at: String,
    pub path: PathBuf,
    /// When the draft file last changed, for sorting newest first.
    modified: SystemTime,
}

pub enum TaskAction {
    /// Open the pull request's diff window with the draft.
    Review(Task),
    /// Open it and go straight to the submit dialog.
    Submit(Task),
    /// Open a pull request a question is about.
    OpenPr(RepoEntry, u64),
}

#[derive(Default)]
pub struct TaskList {
    pub tasks: Vec<Task>,
    scanned: Option<Instant>,
    /// Draft waiting for "Discard?" to be confirmed.
    confirm_discard: Option<PathBuf>,
    pub error: Option<String>,
    expanded: bool,
    /// When each task's pull request was last checked on GitHub.
    checked: HashMap<PathBuf, Instant>,
    /// Open questions from agents.
    pub questions: QuestionTasks,
    /// Conversations the user started with agents.
    pub conversations: ConversationTasks,
    /// A new question arrived; the window should ask for attention.
    attention: bool,
}

impl TaskList {
    pub fn new() -> Self {
        Self {
            expanded: true,
            ..Self::default()
        }
    }

    /// Look for new and changed drafts every few seconds.
    pub fn scan_if_due(&mut self, monitored: &[RepoEntry], ctx: &egui::Context) {
        if self.scanned.is_none_or(|t| t.elapsed() >= SCAN_EVERY) {
            self.scan(monitored);
        }
        ctx.request_repaint_after(SCAN_EVERY);
    }

    /// Nothing to show.
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
            && self.questions.open.is_empty()
            && self.conversations.open.is_empty()
            && self.conversations.error.is_none()
            && self.error.is_none()
            && self.questions.error.is_none()
    }

    /// True once after a new question arrived.
    pub fn take_attention(&mut self) -> bool {
        std::mem::take(&mut self.attention)
    }

    /// The question, conversation and compose dialogs, when open.
    pub fn dialog(&mut self, ctx: &egui::Context, monitored: &[RepoEntry]) -> Option<TaskAction> {
        let q = self.questions.dialog(ctx).map(|a| match a {
            QuestionAction::OpenPr(r, n) => TaskAction::OpenPr(r, n),
        });
        let c = self.conversations.dialogs(ctx, monitored).map(|a| match a {
            ConversationAction::OpenPr(r, n) => TaskAction::OpenPr(r, n),
        });
        q.or(c)
    }

    /// Look at the drafts again on the next frame.
    pub fn rescan(&mut self) {
        self.scanned = None;
    }

    /// Tasks whose pull request should be checked on GitHub now (new ones
    /// and those not checked for a while); they count as checked from now.
    pub fn due_checks(&mut self) -> Vec<Task> {
        let due: Vec<Task> = self
            .tasks
            .iter()
            .filter(|t| {
                self.checked
                    .get(&t.path)
                    .is_none_or(|c| c.elapsed() >= CHECK_EVERY)
            })
            .cloned()
            .collect();
        for t in &due {
            self.checked.insert(t.path.clone(), Instant::now());
        }
        due
    }

    pub fn scan(&mut self, monitored: &[RepoEntry]) {
        self.scanned = Some(Instant::now());
        let mut tasks: Vec<Task> = agent::list_drafts()
            .into_iter()
            .filter(|(_, d)| d.needs_decision())
            .map(|(path, d)| {
                let known = monitored.iter().find(|r| {
                    r.host.eq_ignore_ascii_case(&d.host)
                        && r.owner.eq_ignore_ascii_case(&d.owner)
                        && r.name.eq_ignore_ascii_case(&d.name)
                });
                let repo = known.cloned().unwrap_or_else(|| RepoEntry {
                    path: String::new(),
                    host: d.host.clone(),
                    owner: d.owner.clone(),
                    name: d.name.clone(),
                });
                let count = |kind: ItemKind, status: Option<ItemStatus>| {
                    d.items
                        .iter()
                        .filter(|i| i.kind == kind && status.is_none_or(|s| i.status == s))
                        .count()
                };
                let modified = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                Task {
                    monitored: known.is_some(),
                    repo,
                    number: d.number,
                    title: d.title.clone(),
                    verdict: d.verdict.as_ref().map(|v| v.kind),
                    to_post: count(ItemKind::Comment, Some(ItemStatus::Pending)),
                    left_out: count(ItemKind::Comment, Some(ItemStatus::Skipped)),
                    notes: count(ItemKind::Note, None),
                    updated_at: d.updated_at.clone(),
                    path,
                    modified,
                }
            })
            .collect();
        tasks.sort_by(|a, b| b.modified.cmp(&a.modified));
        self.tasks = tasks;
        if self.questions.scan() {
            self.attention = true;
        }
        if self.conversations.scan() {
            self.attention = true;
        }
    }

    /// The task list; returns what the user asked to do.
    pub fn show(&mut self, ui: &mut egui::Ui, monitored: &[RepoEntry]) -> Option<TaskAction> {
        let mut action = None;
        let mut discard = None;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        ui.horizontal(|ui| {
            let arrow = if self.expanded { "▼" } else { "▶" };
            let (nq, nr) = (self.questions.open.len(), self.tasks.len());
            let na = self.conversations.replies();
            let plural = |n: usize, one: &str, many: &str| {
                format!("{n} {}", if n == 1 { one } else { many })
            };
            let title = RichText::new(format!(
                "{arrow} Tasks: {}, {}, {}",
                plural(na, "reply", "replies"),
                plural(nq, "question", "questions"),
                plural(nr, "review", "reviews")
            ))
            .strong()
            .color(TEAL);
            if ui
                .add(egui::Label::new(title).sense(egui::Sense::click()))
                .on_hover_text(
                    "Questions agents asked with ghvisualize-agent ask, and reviews they \
                     prepared that wait for your decision. Nothing is posted until you \
                     submit it.",
                )
                .clicked()
            {
                self.expanded = !self.expanded;
            }
        });
        if !self.expanded {
            return None;
        }
        if let Some(e) = &self.error {
            ui.colored_label(RED, e);
        }
        let mut dismiss = false;
        if let Some(e) = &self.questions.error {
            ui.horizontal(|ui| {
                ui.colored_label(RED, e);
                dismiss = ui.small_button("✕").clicked();
            });
        }
        if dismiss {
            self.questions.error = None;
        }
        let mut dismiss = false;
        if let Some(e) = &self.conversations.error {
            ui.horizontal(|ui| {
                ui.colored_label(RED, e);
                dismiss = ui.small_button("✕").clicked();
            });
        }
        if dismiss {
            self.conversations.error = None;
        }
        let questions = &mut self.questions;
        let conversations = &mut self.conversations;
        egui::ScrollArea::vertical()
            .id_salt("review-tasks")
            .max_height(220.0)
            .show(ui, |ui| {
                conversations.rows(ui);
                if let Some(QuestionAction::OpenPr(r, n)) = questions.rows(ui, monitored) {
                    action = Some(TaskAction::OpenPr(r, n));
                }
                for t in &self.tasks {
                    ui.horizontal(|ui| {
                        if ui
                            .button("Review")
                            .on_hover_text(
                                "Open the diff with the agent's notes, comments and verdict",
                            )
                            .clicked()
                        {
                            action = Some(TaskAction::Review(t.clone()));
                        }
                        if ui
                            .button("Submit…")
                            .on_hover_text("Choose the verdict and comments and post the review")
                            .clicked()
                        {
                            action = Some(TaskAction::Submit(t.clone()));
                        }
                        if self.confirm_discard.as_ref() == Some(&t.path) {
                            if ui
                                .button(RichText::new("Discard?").color(RED))
                                .on_hover_text("Delete the draft; nothing is posted")
                                .clicked()
                            {
                                discard = Some(t.path.clone());
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_discard = None;
                            }
                        } else if ui
                            .button("🗑")
                            .on_hover_text("Discard the draft without posting anything")
                            .clicked()
                        {
                            self.confirm_discard = Some(t.path.clone());
                        }
                        ui.label(
                            RichText::new(format!("{}/{}", t.repo.owner, t.repo.name)).strong(),
                        )
                        .on_hover_text(if t.monitored {
                            format!("{}\n{}", t.repo.host, t.repo.path)
                        } else {
                            format!("{} (not in the monitored list)", t.repo.host)
                        });
                        ui.label(format!("#{}", t.number));
                        match t.verdict {
                            Some(v) => {
                                let color = match v {
                                    VerdictKind::RequestChanges => ORANGE,
                                    _ => GREEN,
                                };
                                ui.colored_label(color, v.label());
                            }
                            None => {
                                ui.weak("no verdict");
                            }
                        }
                        let mut parts = Vec::new();
                        if t.to_post > 0 {
                            parts.push(format!(
                                "{} comment{} to post",
                                t.to_post,
                                if t.to_post == 1 { "" } else { "s" }
                            ));
                        }
                        if t.left_out > 0 {
                            parts.push(format!("{} left out", t.left_out));
                        }
                        if t.notes > 0 {
                            parts.push(format!(
                                "{} note{}",
                                t.notes,
                                if t.notes == 1 { "" } else { "s" }
                            ));
                        }
                        if !parts.is_empty() {
                            ui.weak(parts.join(" · "));
                        }
                        ui.weak(crate::pr_dialog::since(&t.updated_at, now));
                        if !t.title.is_empty() {
                            ui.add(egui::Label::new(&t.title).truncate());
                        }
                    });
                }
            });
        if let Some(path) = discard {
            self.confirm_discard = None;
            match std::fs::remove_file(&path) {
                Ok(()) => self.error = None,
                Err(e) => self.error = Some(format!("Could not discard {}: {e}", path.display())),
            }
            self.scanned = None;
        }
        action
    }
}
