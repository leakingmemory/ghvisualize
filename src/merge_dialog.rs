// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Confirmation dialog for merging, enabling auto-merge or updating the
//! branch of a pull request.

use eframe::egui::{self, Color32, RichText};

use crate::merge::{MergeMethod, MergeOp, MergeSettings};
use crate::model::PullRequest;

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalKind {
    /// Merge now.
    Merge,
    /// Let GitHub merge once the requirements are met.
    AutoMerge,
    /// Merge the base branch into the PR branch.
    UpdateBranch,
}

/// Where the pull request sits in a stack, for the warnings.
#[derive(Debug, Clone, Default)]
pub struct StackNotes {
    /// The PR whose branch this one targets.
    pub parent: Option<u64>,
    /// The branch the bottom of the stack targets.
    pub root_base: Option<String>,
    /// PRs whose base is this PR's branch.
    pub children: Vec<u64>,
}

pub struct MergeModal {
    pub pr: PullRequest,
    pub kind: ModalKind,
    methods: Vec<MergeMethod>,
    method: Option<MergeMethod>,
    title: String,
    body: String,
    /// Why GitHub cannot merge yet (auto-merge waits for these).
    waiting: Vec<String>,
    warning: Option<String>,
    stack: StackNotes,
    pub busy: bool,
    pub error: Option<String>,
}

pub enum ModalOutcome {
    None,
    Close,
    Confirm(MergeOp),
}

fn default_title(pr: &PullRequest, method: Option<MergeMethod>) -> String {
    match method {
        // GitHub's own default for squash commits.
        Some(MergeMethod::Squash) => format!("{} (#{})", pr.title, pr.number),
        // Leave merge commits to GitHub's default ("Merge pull request #N from …").
        _ => String::new(),
    }
}

impl MergeModal {
    pub fn new(
        pr: PullRequest,
        kind: ModalKind,
        settings: &MergeSettings,
        waiting: Vec<String>,
        warning: Option<String>,
        stack: StackNotes,
    ) -> Self {
        let method = settings.preferred_method();
        Self {
            title: default_title(&pr, method),
            pr,
            kind,
            methods: settings.allowed_methods(),
            method,
            body: String::new(),
            waiting,
            warning,
            stack,
            busy: false,
            error: None,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, id: egui::Id) -> ModalOutcome {
        let mut outcome = ModalOutcome::None;
        let response = egui::Modal::new(id).show(ctx, |ui| {
            ui.set_width(520.0);
            let pr = &self.pr;
            let heading = match self.kind {
                ModalKind::Merge => format!("Merge #{}", pr.number),
                ModalKind::AutoMerge => format!("Auto-merge #{}", pr.number),
                ModalKind::UpdateBranch => format!("Update #{} from {}", pr.number, pr.base_ref),
            };
            ui.heading(heading);
            ui.label(RichText::new(&pr.title).strong());
            ui.horizontal(|ui| {
                ui.label(RichText::new(&pr.head_ref).monospace());
                ui.label(if self.kind == ModalKind::UpdateBranch {
                    "←"
                } else {
                    "→"
                });
                ui.label(RichText::new(&pr.base_ref).monospace());
            });
            ui.add_space(6.0);

            if self.kind == ModalKind::UpdateBranch {
                ui.label(format!(
                    "Merges the latest {} into {} on GitHub, so the pull request is up to date \
                     with its base. This adds a merge commit to the pull request branch.",
                    pr.base_ref, pr.head_ref
                ));
            } else {
                self.notes(ui);
                ui.add_space(6.0);
                if self.methods.is_empty() {
                    ui.colored_label(RED, "The repository allows no merge method.");
                }
                let before = self.method;
                for m in self.methods.clone() {
                    ui.radio_value(&mut self.method, Some(m), m.label());
                }
                if self.method != before && self.title == default_title(&self.pr, before) {
                    self.title = default_title(&self.pr, self.method);
                }
                if self.method.is_some_and(MergeMethod::has_message) {
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.title)
                            .hint_text("Commit title (GitHub's default when empty)")
                            .desired_width(f32::INFINITY),
                    );
                    ui.add(
                        egui::TextEdit::multiline(&mut self.body)
                            .hint_text("Commit message (GitHub's default when empty)")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                }
            }

            if let Some(e) = &self.error {
                ui.add_space(4.0);
                ui.colored_label(RED, e);
            }
            ui.add_space(8.0);
            ui.separator();
            ui.horizontal(|ui| {
                let label = match self.kind {
                    ModalKind::Merge => format!("Merge #{}", self.pr.number),
                    ModalKind::AutoMerge => "Enable auto-merge".to_string(),
                    ModalKind::UpdateBranch => "Update branch".to_string(),
                };
                let ready = self.kind == ModalKind::UpdateBranch || self.method.is_some();
                if ui
                    .add_enabled(!self.busy && ready, egui::Button::new(label))
                    .clicked()
                {
                    outcome = ModalOutcome::Confirm(self.op());
                }
                if ui
                    .add_enabled(!self.busy, egui::Button::new("Cancel"))
                    .clicked()
                {
                    outcome = ModalOutcome::Close;
                }
                if self.busy {
                    ui.spinner();
                }
            });
        });
        if response.should_close() && !self.busy && matches!(outcome, ModalOutcome::None) {
            outcome = ModalOutcome::Close;
        }
        outcome
    }

    fn notes(&self, ui: &mut egui::Ui) {
        let pr = &self.pr;
        if self.kind == ModalKind::AutoMerge {
            ui.label(format!(
                "GitHub merges this pull request by itself once nothing blocks it any more. \
                 Waiting for: {}.",
                self.waiting.join(", ")
            ));
        }
        if let Some(w) = &self.warning {
            ui.colored_label(ORANGE, format!("Note: {w}."));
        }
        if let (Some(parent), Some(root)) = (self.stack.parent, &self.stack.root_base) {
            ui.colored_label(
                ORANGE,
                format!(
                    "This pull request is stacked on #{parent}: it merges into {}, the branch \
                     of #{parent}, not into {root}.",
                    pr.base_ref
                ),
            );
        }
        if !self.stack.children.is_empty()
            && matches!(self.method, Some(MergeMethod::Squash | MergeMethod::Rebase))
        {
            let kids: Vec<String> = self
                .stack
                .children
                .iter()
                .map(|n| format!("#{n}"))
                .collect();
            ui.colored_label(
                ORANGE,
                format!(
                    "{} build on this branch. After a {} merge they show this pull request's \
                     changes again until they are rebased onto {}.",
                    kids.join(", "),
                    self.method.map(MergeMethod::rest_name).unwrap_or_default(),
                    pr.base_ref
                ),
            );
        }
    }

    fn op(&self) -> MergeOp {
        let pr = &self.pr;
        let method = self.method.unwrap_or(MergeMethod::Merge);
        match self.kind {
            ModalKind::Merge => MergeOp::Merge {
                number: pr.number,
                head_oid: pr.head_oid.clone(),
                method,
                title: self.title.clone(),
                body: self.body.clone(),
            },
            ModalKind::AutoMerge => MergeOp::EnableAutoMerge {
                number: pr.number,
                pr_id: pr.id.clone(),
                head_oid: pr.head_oid.clone(),
                method,
                title: self.title.clone(),
                body: self.body.clone(),
            },
            ModalKind::UpdateBranch => MergeOp::UpdateBranch {
                number: pr.number,
                head_oid: pr.head_oid.clone(),
            },
        }
    }
}
