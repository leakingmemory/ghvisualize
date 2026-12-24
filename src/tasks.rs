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
/// How high the list may grow before it scrolls, by default, as a share of
/// the window's height.
const DEFAULT_SHARE: f32 = 0.4;
/// The most of the window's height the list may be dragged to.
const MAX_SHARE: f32 = 0.75;
/// The least the list may be dragged to (about two rows).
const MIN_HEIGHT: f32 = 48.0;

/// How high the list may grow before it scrolls in a window `window` points
/// high: the height the user dragged it to (`chosen`) or the default share
/// of the window, kept between [`MIN_HEIGHT`] and [`MAX_SHARE`] of the window,
/// in whole points.
fn list_limit(chosen: Option<f32>, window: f32) -> f32 {
    let max = (window * MAX_SHARE).max(MIN_HEIGHT);
    chosen
        .unwrap_or(window * DEFAULT_SHARE)
        .clamp(MIN_HEIGHT, max)
        .round()
}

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
    /// How high the list may grow before it scrolls, as the user dragged
    /// it; `None` for the default share of the window.
    pub list_height: Option<f32>,
    /// The user changed `list_height`; it should be saved.
    resized: bool,
    /// Where the list was drawn in this pass and the height of its rows;
    /// `None` while it is collapsed.
    list: Option<(egui::Rect, f32)>,
    /// The panel's height without the list, and the height of the list's
    /// rows (`None` while collapsed), as measured in the last pass.
    measured: Option<(f32, Option<f32>)>,
    /// The frame in which a pass was last discarded to lay the panel out
    /// again.
    discarded_in: Option<u64>,
    /// What the panel was last corrected for (row height and limit, in
    /// whole points), and how many more corrections that may still get: if
    /// the measured and the given height never agree, the panel must not
    /// repaint frame after frame.
    settle: Option<((Option<i32>, i32), u8)>,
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
            && self.conversations.drafts.is_empty()
            && self.conversations.error.is_none()
            && self.error.is_none()
            && self.questions.error.is_none()
    }

    /// True once after a new question arrived.
    pub fn take_attention(&mut self) -> bool {
        std::mem::take(&mut self.attention)
    }

    /// True once after the user changed the list's height.
    pub fn take_resized(&mut self) -> bool {
        std::mem::take(&mut self.resized)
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

    /// The task panel at the top of the window; returns what the user asked
    /// to do. The panel is as high as its contents, the list growing up to
    /// its limit before it scrolls. Dragging the panel's bottom edge changes
    /// the limit, double-clicking it goes back to the default.
    pub fn panel(&mut self, ui: &mut egui::Ui, monitored: &[RepoEntry]) -> Option<TaskAction> {
        let ctx = ui.ctx().clone();
        let limit = list_limit(self.list_height, ctx.content_rect().height());
        // A panel is laid out in the room it had in the last frame, which
        // would keep the list as high as it was; give it the height its
        // contents had in the last pass instead, with the list at its limit.
        let height = match self.measured {
            Some((fixed, rows)) => fixed + rows.map_or(0.0, |r| r.min(limit)),
            // A guess, corrected right below.
            None => limit,
        };
        // The list is as high as its rows were, up to the limit, even when
        // the panel was given less room.
        let list_min = self
            .measured
            .and_then(|(_, rows)| rows)
            .map_or(0.0, |rows| rows.min(limit));
        let shown = egui::Panel::top("review-tasks")
            .exact_size(height)
            .show(ui, |ui| {
                let top = ui.max_rect().top();
                let contents = ui.scope(|ui| self.show(ui, monitored, limit, list_min));
                (contents.inner, top, contents.response.rect.bottom() - top)
            });
        let (action, top, contents) = shown.inner;
        let panel = shown.response.rect;
        // The height the contents need, whatever height they were given:
        // their own height plus the panel's margin above and (the same)
        // below them.
        let wanted = contents + 2.0 * (top - panel.top());
        let list_height = self.list.map_or(0.0, |(r, _)| r.height());
        let fixed = wanted - list_height;
        // Never lay the panel out from a nonsensical measurement.
        self.measured =
            (fixed.is_finite() && fixed >= 0.0).then(|| (fixed, self.list.map(|(_, rows)| rows)));
        // Corrections are allowed again only when the rows or the limit
        // change, so a height that never quite settles cannot keep the app
        // repainting (and busy) forever.
        let key = (
            self.list.map(|(_, rows)| rows.round() as i32),
            limit.round() as i32,
        );
        let left = match self.settle {
            Some((k, left)) if k == key => left,
            _ => 3,
        };
        if (wanted - height).abs() > 0.5 && left > 0 {
            self.settle = Some((key, left - 1));
            // Rows came or went: lay the frame out again rather than show the
            // panel cut off or with a gap, though not frame after frame.
            let frame = ctx.cumulative_frame_nr();
            if self.discarded_in.is_some_and(|f| f + 1 >= frame) {
                ctx.request_repaint();
            } else {
                self.discarded_in = Some(frame);
                ctx.request_discard("task list changed height");
            }
        }
        self.resize_handle(ui, panel);
        action
    }

    /// The task list in the panel, with the list at most `limit` high.
    fn show(
        &mut self,
        ui: &mut egui::Ui,
        monitored: &[RepoEntry],
        limit: f32,
        list_min: f32,
    ) -> Option<TaskAction> {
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
            let mut title = format!(
                "{arrow} Tasks: {}, {}, {}",
                plural(na, "reply", "replies"),
                plural(nq, "question", "questions"),
                plural(nr, "review", "reviews")
            );
            let drafts = self.conversations.drafts.len();
            if drafts > 0 {
                title.push_str(&format!(
                    " ({})",
                    plural(drafts, "unsent draft", "unsent drafts")
                ));
            }
            let title = RichText::new(title).strong().color(TEAL);
            if ui
                .add(egui::Label::new(title).sense(egui::Sense::click()))
                .on_hover_text(
                    "Questions agents asked with ghvisualize-agent ask, and reviews they \
                     prepared that wait for your decision. Nothing is posted until you \
                     submit it. Your own unsent drafts for agents are at the end of \
                     the list.\n\nDrag the bottom edge of the panel to make the list \
                     taller or shorter; double-click the edge for the default height.",
                )
                .clicked()
            {
                self.expanded = !self.expanded;
            }
        });
        self.list = None;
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
        // Where the list starts: the room it takes in the layout is measured
        // from here (its inner rect does not shrink with few rows).
        let list_top = ui.cursor().top();
        let list = egui::ScrollArea::vertical()
            .id_salt("review-tasks")
            .max_height(limit)
            // As high as its rows up to the limit, whatever room the panel
            // has, so its height can be measured.
            .min_scrolled_height(list_min)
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
                // Last: nobody waits for these.
                conversations.draft_rows(ui);
            });
        let taken = ui.min_rect().bottom() - list_top;
        let mut rect = list.inner_rect;
        rect.set_height(taken.max(0.0));
        self.list = Some((rect, list.content_size.y));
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

    /// The bottom edge of the task panel, which was drawn at `panel` in the
    /// parent `ui`: dragging it sets how high the list may grow, and a
    /// double-click goes back to the default.
    fn resize_handle(&mut self, ui: &egui::Ui, panel: egui::Rect) {
        let Some((list, _)) = self.list else {
            return;
        };
        let id = egui::Id::unique("review-tasks-resize");
        let grab = ui.style().interaction.resize_grab_radius_side;
        let edge = egui::Rect::from_x_y_ranges(
            panel.x_range(),
            panel.bottom() - grab..=panel.bottom() + grab,
        );
        let response = ui
            .interact(edge, id, egui::Sense::click_and_drag())
            .on_hover_and_drag_cursor(egui::CursorIcon::ResizeVertical);
        if response.double_clicked() {
            self.list_height = None;
            self.resized = true;
        } else if response.dragged() || response.drag_stopped() {
            if let Some(pointer) = response.interact_pointer_pos() {
                // The panel's bottom edge follows the pointer.
                let wanted = list.height() + pointer.y - panel.bottom();
                let window = ui.ctx().content_rect().height();
                self.list_height = Some(list_limit(Some(wanted), window));
            }
            // Saved once, when the edge is let go.
            self.resized |= response.drag_stopped();
        }
        let state = egui::HighlightState::from(&response);
        let stroke = ui.resize_line_stroke(id, state, egui::Stroke::NONE);
        if stroke.width > 0.0 {
            ui.painter()
                .hline(panel.x_range(), panel.bottom() - 0.5 * stroke.width, stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_limit_defaults_to_a_share_of_the_window() {
        assert_eq!(list_limit(None, 1000.0), 400.0);
        assert_eq!(list_limit(None, 600.0), 240.0);
        // Never below the minimum, even in a tiny window.
        assert_eq!(list_limit(None, 50.0), MIN_HEIGHT);
    }

    #[test]
    fn list_limit_keeps_a_chosen_height_within_bounds() {
        assert_eq!(list_limit(Some(300.0), 1000.0), 300.0);
        assert_eq!(list_limit(Some(10.0), 1000.0), MIN_HEIGHT);
        assert_eq!(list_limit(Some(5000.0), 1000.0), 750.0);
        // A height chosen in a larger window shrinks with the window.
        assert_eq!(list_limit(Some(700.0), 600.0), 450.0);
        // Whole points, so the panel's height comes out the same each frame.
        assert_eq!(list_limit(Some(123.4), 1000.0), 123.0);
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    /// The panel, laid out frame after frame without a window: it must
    /// leave the rest of the window where it belongs (a broken measurement
    /// once laid the panel out with a negative height, which blanked the
    /// whole window) and settle, not repaint forever.
    #[test]
    fn panel_lays_out_and_settles() {
        let ctx = egui::Context::default();
        let mut tasks = TaskList::new();
        let mut tops = Vec::new();
        let mut idle = false;
        for frame in 0..6 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                time: Some(frame as f64),
                ..Default::default()
            };
            let mut central = egui::Rect::NOTHING;
            let mut out = ctx.run_ui(input, |ui| {
                tasks.panel(ui, &[]);
                central = egui::CentralPanel::default()
                    .show(ui, |ui| ui.label("central"))
                    .response
                    .rect;
            });
            out.textures_delta.clear();
            let (fixed, _) = tasks.measured.expect("measured");
            assert!(fixed.is_finite() && fixed > 0.0, "fixed part {fixed}");
            assert!(central.top() > 0.0 && central.top() < 400.0, "{central:?}");
            tops.push(central.top());
            idle = out
                .viewport_output
                .values()
                .all(|v| v.repaint_delay > std::time::Duration::from_secs(1));
        }
        // The same layout every frame, and nothing left to repaint.
        assert!(tops.windows(2).all(|w| w[0] == w[1]), "{tops:?}");
        assert!(idle);
    }

    /// A draft alone shows the panel, counted apart from what waits for
    /// the user.
    #[test]
    fn panel_shows_unsent_drafts() {
        use crate::conversation::{self, ConvKind, ConvStatus, Conversation};
        let dir = std::env::temp_dir().join(format!("ghvisualize-panel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut c =
            Conversation::compose(ConvKind::Task, "", "", None, "Clean up later", &[]).unwrap();
        c.status = ConvStatus::Draft;
        conversation::add_new(&dir, c).unwrap();
        let mut tasks = TaskList::new();
        tasks.conversations = ConversationTasks::in_dir(dir.clone());
        assert!(tasks.is_empty());
        assert!(!tasks.conversations.scan(), "nothing new for the user");
        assert!(!tasks.is_empty());

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut last = None;
        for frame in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                time: Some(frame as f64),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                tasks.panel(ui, &[]);
            });
            out.textures_delta.clear();
            last = Some(out);
        }
        let out = last.unwrap();
        for text in [
            "Tasks: 0 replies, 0 questions, 0 reviews (1 unsent draft)",
            "DRAFT",
            "Clean up later",
        ] {
            assert!(
                crate::copy_ui::testing::find(&out, text).is_some(),
                "{text}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
