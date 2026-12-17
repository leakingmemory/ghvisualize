// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Window showing the diff of one pull request, with its review threads and
//! the review draft an agent prepared for it.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, FontId, RichText, Sense, TextStyle, text::LayoutJob};

use crate::agent::{self, ItemKind, ItemStatus, ReviewDraft, VerdictKind};
use crate::backend::{ReviewSubmission, SubmitComment, ThreadOp};
use crate::conversation::ConvKind;
use crate::diff::{Diff, FileDiff, FileStatus, LineKind};
use crate::model::{
    AgentRef, AuthorKind, PullRequest, RepoEntry, Review, ReviewComment, ReviewThread,
};
use crate::question::FileRef;
use crate::review::{self, Placement};
use crate::stack::StackContext;

const GREEN: Color32 = Color32::from_rgb(60, 170, 80);
const RED: Color32 = Color32::from_rgb(220, 60, 60);
const BLUE: Color32 = Color32::from_rgb(90, 140, 220);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const PURPLE: Color32 = Color32::from_rgb(150, 110, 230);
/// Agent notes (for the reviewer only).
const TEAL: Color32 = Color32::from_rgb(40, 165, 165);
/// Comment text is wrapped at this many characters.
const COMMENT_WIDTH: usize = 100;
/// Comment rows start under the code, past the two line-number columns.
const COMMENT_INDENT: &str = "            ";
/// How often to look for changes to the review draft file.
const DRAFT_POLL: Duration = Duration::from_secs(1);

/// One fixed-height row of the flattened diff, so only visible rows are drawn.
#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Note(&'static str),
    Hunk(usize, usize),
    Line(usize, usize, usize),
    /// A heading above threads on files that are not in the diff.
    Section(&'static str),
    /// A thread's header (click to open or close it).
    Thread(usize),
    /// Author and age of a comment (click to open it on GitHub).
    Comment(usize, usize),
    /// One wrapped line of a comment's text.
    Body(usize, usize, usize),
}

/// What a click on a row asks for.
enum Click {
    ToggleFile(usize),
    ToggleThread(usize),
    OpenUrl(String),
    /// Include a staged comment in the review, or leave it out.
    ToggleInclude(String),
    /// Do something on GitHub right away.
    Op(ThreadOp),
    /// Ask for a reason or a confirmation first.
    Form(FormKind),
    /// Ask an agent about a diff line (file, hunk, line).
    AskAgent(ConvKind, usize, usize, usize),
}

/// What a small dialog asks for before acting on GitHub.
#[derive(Clone)]
enum FormKind {
    /// Resolve a thread with a reason posted as a reply.
    ResolveWithReason { thread_id: String, place: String },
    /// Dismiss a review; GitHub needs a message, so an empty one gets a default.
    DismissReview { review_id: String, who: String },
    DeleteComment {
        comment_id: String,
        author: String,
        preview: String,
    },
}

struct ActionForm {
    kind: FormKind,
    text: String,
    busy: bool,
    error: Option<String>,
}

/// GitHub's reasons for hiding a comment, with their labels.
const HIDE_REASONS: [(&str, &str); 6] = [
    ("OUTDATED", "Outdated"),
    ("RESOLVED", "Resolved"),
    ("DUPLICATE", "Duplicate"),
    ("OFF_TOPIC", "Off-topic"),
    ("SPAM", "Spam"),
    ("ABUSE", "Abuse"),
];

/// What a thread in the combined list is.
#[derive(Clone, PartialEq, Eq)]
enum ThreadKey {
    /// Index into the GitHub threads.
    GitHub(usize),
    /// Id of a draft item.
    Agent(String),
}

/// The review being prepared in the submit dialog.
struct SubmitForm {
    event: &'static str,
    body: String,
    comments: Vec<FormComment>,
    error: Option<String>,
    busy: bool,
}

struct FormComment {
    id: String,
    include: bool,
    location: String,
    body: String,
    item: agent::DraftItem,
}

pub struct DiffWindow {
    pub repo: RepoEntry,
    pub pr: PullRequest,
    /// Set when the PR is based on another PR's branch.
    pub stack: Option<StackContext>,
    /// Diff the whole stack (from the bottom PR's base) instead of this PR alone.
    pub whole_stack: bool,
    pub open: bool,
    pub loading: bool,
    diff: Option<Result<Diff, String>>,
    /// Where the diff came from when it was not GitHub.
    source_note: Option<String>,
    /// Indices of collapsed files.
    collapsed: HashSet<usize>,
    rows: Vec<Row>,
    /// Row to scroll to on the next frame.
    scroll_to: Option<usize>,
    /// Review comment threads from GitHub; None while loading.
    threads: Option<Result<Vec<ReviewThread>, String>>,
    /// GitHub threads shown open (unresolved, current ones start open).
    gh_open: HashSet<usize>,
    /// Agent items folded by the user.
    agent_closed: HashSet<String>,
    /// The shown threads: GitHub's, then the draft's items on files.
    all: Vec<ReviewThread>,
    keys: Vec<ThreadKey>,
    /// Each shown thread's comments, wrapped into lines.
    wrapped: Vec<Vec<Vec<String>>>,
    open_threads: HashSet<usize>,
    placement: Placement,
    show_comments: bool,
    show_agent: bool,
    /// The agent's review draft for this pull request.
    draft: Option<ReviewDraft>,
    draft_path: Option<PathBuf>,
    draft_error: Option<String>,
    /// Modification time and size of the draft file when last read.
    draft_stamp: Option<(SystemTime, u64)>,
    draft_checked: Option<Instant>,
    submit: Option<SubmitForm>,
    /// Result of the last submitted review: its URL, or the error.
    submit_message: Option<Result<String, String>>,
    /// The pull request's submitted reviews; None while loading.
    reviews: Option<Result<Vec<Review>, String>>,
    /// Open reason / confirmation dialog.
    form: Option<ActionForm>,
    /// A GitHub action chosen this frame, for `show` to return.
    pending_op: Option<ThreadOp>,
    /// An "ask an agent" chosen this frame, for `show` to return.
    pending_ask: Option<(ConvKind, Option<FileRef>, String)>,
    /// A GitHub action is running.
    op_busy: bool,
    /// Result of the last GitHub action.
    op_message: Option<Result<String, String>>,
}

pub enum DiffAction {
    None,
    Refresh,
    /// Post this review; the ids are the draft items it posts.
    Submit(ReviewSubmission, Vec<String>),
    /// Resolve, delete, hide or dismiss something on GitHub.
    ThreadOp(ThreadOp),
    /// Ask an agent a question, or give it a task, about a line: open the
    /// Ask an agent dialog with this reference and message filled in.
    AskAgent(ConvKind, Option<FileRef>, String),
}

impl DiffWindow {
    pub fn new(repo: RepoEntry, pr: PullRequest, stack: Option<StackContext>) -> Self {
        let draft_path = agent::draft_path(&repo, pr.number).ok();
        let mut w = Self {
            repo,
            pr,
            stack,
            whole_stack: false,
            open: true,
            loading: false,
            diff: None,
            source_note: None,
            collapsed: HashSet::new(),
            rows: Vec::new(),
            scroll_to: None,
            threads: None,
            gh_open: HashSet::new(),
            agent_closed: HashSet::new(),
            all: Vec::new(),
            keys: Vec::new(),
            wrapped: Vec::new(),
            open_threads: HashSet::new(),
            placement: Placement::default(),
            show_comments: true,
            show_agent: true,
            draft: None,
            draft_path,
            draft_error: None,
            draft_stamp: None,
            draft_checked: None,
            submit: None,
            submit_message: None,
            reviews: None,
            form: None,
            pending_op: None,
            pending_ask: None,
            op_busy: false,
            op_message: None,
        };
        w.reload_draft_if_changed();
        w
    }

    pub fn set_threads(&mut self, result: Result<Vec<ReviewThread>, String>) {
        if let Ok(threads) = &result {
            self.gh_open = (0..threads.len())
                .filter(|&i| !threads[i].is_resolved && !threads[i].is_outdated)
                .collect();
        }
        self.threads = Some(result);
        self.rebuild_rows();
    }

    pub fn set_reviews(&mut self, result: Result<Vec<Review>, String>) {
        self.reviews = Some(result);
    }

    /// A GitHub action finished; the caller reloads threads and reviews.
    pub fn thread_op_done(&mut self, result: Result<String, String>) {
        self.op_busy = false;
        match (&mut self.form, result) {
            (Some(f), Err(e)) => {
                f.busy = false;
                f.error = Some(e);
            }
            (_, result) => {
                self.form = None;
                self.op_message = Some(result);
            }
        }
    }

    pub fn key(&self) -> String {
        diff_key(&self.repo, self.pr.number)
    }

    pub fn set_result(&mut self, result: Result<(Diff, Option<String>), String>) {
        let result = result.map(|(diff, note)| {
            self.source_note = note;
            diff
        });
        self.loading = false;
        self.collapsed.clear();
        self.diff = Some(result);
        self.rebuild_rows();
    }

    /// Re-read the draft file when it changed (the agent writes it while the
    /// window is open).
    fn reload_draft_if_changed(&mut self) {
        let Some(path) = &self.draft_path else { return };
        self.draft_checked = Some(Instant::now());
        let stamp = std::fs::metadata(path)
            .ok()
            .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
        if stamp == self.draft_stamp {
            return;
        }
        self.draft_stamp = stamp;
        match agent::load(path) {
            Ok(d) => {
                self.draft = d.filter(|d| !d.is_empty());
                self.draft_error = None;
            }
            Err(e) => self.draft_error = Some(format!("{e:#}")),
        }
        self.rebuild_rows();
    }

    /// Change a draft item and write the draft back.
    fn update_item(&mut self, id: &str, f: impl Fn(&mut agent::DraftItem)) {
        let Some(path) = self.draft_path.clone() else {
            return;
        };
        // Start from the file: the agent may have added items since.
        let result = agent::load(&path).and_then(|d| {
            let mut d = d.ok_or_else(|| anyhow::anyhow!("the draft was deleted"))?;
            if let Some(item) = d.item_mut(id) {
                f(item);
            }
            agent::save(&path, &mut d)
        });
        if let Err(e) = result {
            self.draft_error = Some(format!("{e:#}"));
        }
        self.reload_draft_if_changed();
    }

    /// A review was posted (or failed). Marks the posted items in the draft.
    pub fn submitted(&mut self, result: Result<String, String>, ids: &[String], event: &str) {
        match result {
            Ok(url) => {
                self.submit = None;
                if let Some(path) = self.draft_path.clone() {
                    let r = agent::load(&path).and_then(|d| match d {
                        Some(mut d) => {
                            // Settled, whatever was chosen: the task is done.
                            d.record_submission(ids, event, &url);
                            agent::save(&path, &mut d)
                        }
                        None => Ok(()),
                    });
                    if let Err(e) = r {
                        self.draft_error = Some(format!("{e:#}"));
                    }
                }
                self.reload_draft_if_changed();
                self.submit_message = Some(Ok(url));
            }
            Err(e) => match &mut self.submit {
                Some(f) => {
                    f.busy = false;
                    f.error = Some(e);
                }
                None => self.submit_message = Some(Err(e)),
            },
        }
    }

    /// Combine GitHub's threads and the draft's items into the shown list.
    fn combine(&mut self) {
        self.all.clear();
        self.keys.clear();
        if self.show_comments {
            if let Some(Ok(t)) = &self.threads {
                for (i, th) in t.iter().enumerate() {
                    self.all.push(th.clone());
                    self.keys.push(ThreadKey::GitHub(i));
                }
            }
        }
        if self.show_agent {
            if let Some(d) = &self.draft {
                for item in d.items.iter().filter(|i| i.path.is_some()) {
                    self.all.push(item_thread(item, &self.pr.head_oid));
                    self.keys.push(ThreadKey::Agent(item.id.clone()));
                }
            }
        }
        self.wrapped = self
            .all
            .iter()
            .map(|t| {
                t.comments
                    .iter()
                    .map(|c| match (&c.is_minimized, &c.minimized_reason) {
                        // GitHub folds hidden comments; so does the diff.
                        (true, r) => vec![format!(
                            "(hidden{}; right-click the line above to show it)",
                            r.as_deref().map(|r| format!(" as {r}")).unwrap_or_default()
                        )],
                        _ => review::wrap(&c.body, COMMENT_WIDTH),
                    })
                    .collect()
            })
            .collect();
        self.open_threads = self
            .keys
            .iter()
            .enumerate()
            .filter(|(_, k)| match k {
                ThreadKey::GitHub(g) => self.gh_open.contains(g),
                ThreadKey::Agent(id) => !self.agent_closed.contains(id),
            })
            .map(|(i, _)| i)
            .collect();
    }

    fn rebuild_rows(&mut self) {
        self.combine();
        self.rows.clear();
        let Some(Ok(diff)) = &self.diff else { return };
        self.placement = review::place(diff, &self.all, self.whole_stack);
        let (placement, wrapped, open) = (&self.placement, &self.wrapped, &self.open_threads);
        let rows = &mut self.rows;
        let push_thread = |rows: &mut Vec<Row>, ti: usize| {
            rows.push(Row::Thread(ti));
            if open.contains(&ti) {
                for (ci, lines) in wrapped[ti].iter().enumerate() {
                    rows.push(Row::Comment(ti, ci));
                    rows.extend((0..lines.len()).map(|li| Row::Body(ti, ci, li)));
                }
            }
        };
        if !placement.elsewhere.is_empty() {
            rows.push(Row::Section("Comments on files that are not in this diff"));
            for &ti in &placement.elsewhere {
                push_thread(rows, ti);
            }
        }
        for (fi, f) in diff.files.iter().enumerate() {
            rows.push(Row::File(fi));
            if self.collapsed.contains(&fi) {
                continue;
            }
            for &ti in placement.at_file.get(&fi).into_iter().flatten() {
                push_thread(rows, ti);
            }
            if f.binary {
                rows.push(Row::Note("Binary file not shown"));
            } else if f.hunks.is_empty() {
                let note = match (f.status, &f.mode_change) {
                    (FileStatus::Renamed, _) => "Renamed without changes",
                    (_, Some(_)) => "File mode changed",
                    _ => "No content changes",
                };
                rows.push(Row::Note(note));
            }
            for (hi, h) in f.hunks.iter().enumerate() {
                rows.push(Row::Hunk(fi, hi));
                for li in 0..h.lines.len() {
                    rows.push(Row::Line(fi, hi, li));
                    for &ti in placement.at_line.get(&(fi, hi, li)).into_iter().flatten() {
                        push_thread(rows, ti);
                    }
                }
            }
        }
    }

    fn toggle_thread(&mut self, ti: usize) {
        match self.keys.get(ti).cloned() {
            Some(ThreadKey::GitHub(g)) => {
                if !self.gh_open.remove(&g) {
                    self.gh_open.insert(g);
                }
            }
            Some(ThreadKey::Agent(id)) => {
                if !self.agent_closed.remove(&id) {
                    self.agent_closed.insert(id);
                }
            }
            None => {}
        }
        self.rebuild_rows();
    }

    fn toggle(&mut self, fi: usize) {
        if !self.collapsed.remove(&fi) {
            self.collapsed.insert(fi);
        }
        self.rebuild_rows();
    }

    fn set_all_collapsed(&mut self, collapsed: bool) {
        self.collapsed.clear();
        if collapsed {
            if let Some(Ok(d)) = &self.diff {
                self.collapsed.extend(0..d.files.len());
            }
        }
        self.rebuild_rows();
    }

    fn jump_to_file(&mut self, fi: usize) {
        if self.collapsed.remove(&fi) {
            self.rebuild_rows();
        }
        self.scroll_to = self
            .rows
            .iter()
            .position(|r| matches!(r, Row::File(i) if *i == fi));
    }

    pub fn show(&mut self, ctx: &egui::Context) -> DiffAction {
        let mut action = DiffAction::None;
        if self.draft_checked.is_none_or(|t| t.elapsed() >= DRAFT_POLL) {
            self.reload_draft_if_changed();
        }
        ctx.request_repaint_after(DRAFT_POLL);
        let mut open = self.open;
        egui::Window::new(format!(
            "#{} {} — {}",
            self.pr.number,
            self.pr.title,
            self.repo.display_name()
        ))
        .id(egui::Id::unique(("pr-diff", self.key())))
        .open(&mut open)
        .default_size([1200.0, 700.0])
        .resizable(true)
        .collapsible(true)
        .show(ctx, |ui| {
            self.toolbar(ui, &mut action);
            if let Some(note) = &self.source_note {
                ui.weak(note);
            }
            self.review_panel(ui);
            self.reviews_section(ui);
            self.op_status(ui);
            ui.separator();
            match &self.diff {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading diff…");
                        ui.weak("(diffs too large for GitHub are fetched and diffed in the local clone, which can take a while)");
                    });
                }
                Some(Err(e)) => {
                    ui.colored_label(RED, format!("Could not load the diff: {e}"));
                }
                Some(Ok(_)) => {
                    egui::Panel::left(egui::Id::unique(("pr-diff-files", self.key())))
                        .resizable(true)
                        .default_size(280.0)
                        .show(ui, |ui| self.file_list(ui));
                    self.diff_rows(ui);
                }
            }
        });
        self.open = open;
        if let Some(a) = self.submit_dialog(ctx) {
            action = a;
        }
        if let Some(op) = self.action_dialog(ctx) {
            self.pending_op = Some(op);
        }
        if let Some((kind, r, message)) = self.pending_ask.take() {
            return DiffAction::AskAgent(kind, r, message);
        }
        if let Some(op) = self.pending_op.take() {
            if !self.op_busy {
                self.op_busy = true;
                self.op_message = None;
                action = DiffAction::ThreadOp(op);
            }
        }
        action
    }

    /// The submitted reviews, with Dismiss for approvals and change requests.
    fn reviews_section(&mut self, ui: &mut egui::Ui) {
        let Some(Ok(reviews)) = &self.reviews else {
            if let Some(Err(e)) = &self.reviews {
                ui.colored_label(RED, "reviews unavailable")
                    .on_hover_text(e.as_str());
            }
            return;
        };
        if reviews.is_empty() {
            return;
        }
        let blocking = reviews
            .iter()
            .filter(|r| r.state == "APPROVED" || r.state == "CHANGES_REQUESTED")
            .count();
        let mut form = None;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        egui::CollapsingHeader::new(format!(
            "Reviews ({}, {blocking} approving or requesting changes)",
            reviews.len()
        ))
        .id_salt(("reviews", self.key()))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("reviews-list")
                .max_height(160.0)
                .show(ui, |ui| {
                    for r in reviews {
                        ui.horizontal(|ui| {
                            let (label, color) = match r.state.as_str() {
                                "APPROVED" => ("approved", GREEN),
                                "CHANGES_REQUESTED" => ("changes requested", ORANGE),
                                "DISMISSED" => ("dismissed", ui.visuals().weak_text_color()),
                                _ => ("commented", ui.visuals().text_color()),
                            };
                            ui.label(RichText::new(&r.author).strong());
                            ui.colored_label(color, label);
                            ui.weak(crate::pr_dialog::since(&r.submitted_at, now));
                            if matches!(r.state.as_str(), "APPROVED" | "CHANGES_REQUESTED")
                                && ui
                                    .small_button("Dismiss…")
                                    .on_hover_text(
                                        "Dismiss this review, with or without a reason. \
                                         It no longer counts for merging.",
                                    )
                                    .clicked()
                            {
                                form = Some(FormKind::DismissReview {
                                    review_id: r.id.clone(),
                                    who: r.author.clone(),
                                });
                            }
                            if !r.url.is_empty() {
                                ui.hyperlink_to("open", &r.url);
                            }
                            let first = r.body.lines().find(|l| !l.trim().is_empty());
                            if let Some(first) = first {
                                ui.add(egui::Label::new(first).truncate())
                                    .on_hover_text(&r.body);
                            }
                        });
                    }
                });
        });
        if let Some(kind) = form {
            self.open_form(kind);
        }
    }

    fn op_status(&mut self, ui: &mut egui::Ui) {
        if self.op_busy && self.form.is_none() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working on GitHub…");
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
    }

    fn open_form(&mut self, kind: FormKind) {
        self.form = Some(ActionForm {
            kind,
            text: String::new(),
            busy: false,
            error: None,
        });
    }

    /// The reason / confirmation dialog. Returns the action to run.
    fn action_dialog(&mut self, ctx: &egui::Context) -> Option<ThreadOp> {
        let id = egui::Id::unique(("thread-action", self.key()));
        let form = self.form.as_mut()?;
        let mut close = false;
        let mut confirm = false;
        let response = egui::Modal::new(id).show(ctx, |ui| {
            ui.set_width(520.0);
            let (heading, button) = match &form.kind {
                FormKind::ResolveWithReason { place, .. } => {
                    ui.heading("Resolve conversation");
                    ui.weak(place.as_str());
                    ui.label(
                        "The reason is posted as a reply in the conversation, which is then \
                         resolved. Leave it empty to resolve without a reply.",
                    );
                    (true, "Resolve")
                }
                FormKind::DismissReview { who, .. } => {
                    ui.heading(format!("Dismiss {who}'s review"));
                    ui.label(format!(
                        "The review stops counting for merging. GitHub shows the reason to \
                         everyone; without one it says \"{}\"",
                        crate::backend::DEFAULT_DISMISS_MESSAGE
                    ));
                    (true, "Dismiss review")
                }
                FormKind::DeleteComment {
                    author, preview, ..
                } => {
                    ui.heading("Delete comment");
                    ui.label(format!(
                        "Delete this comment by {author}? This cannot be undone."
                    ));
                    ui.weak(preview.as_str());
                    (false, "Delete")
                }
            };
            if heading {
                ui.add(
                    egui::TextEdit::multiline(&mut form.text)
                        .hint_text("Reason (optional)")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
            }
            if let Some(e) = &form.error {
                ui.colored_label(RED, e);
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!form.busy, egui::Button::new(button))
                    .clicked()
                {
                    confirm = true;
                }
                if ui
                    .add_enabled(!form.busy, egui::Button::new("Cancel"))
                    .clicked()
                {
                    close = true;
                }
                if form.busy {
                    ui.spinner();
                }
            });
        });
        if (close || response.should_close()) && !form.busy {
            self.form = None;
            return None;
        }
        if !confirm || self.op_busy {
            return None;
        }
        form.busy = true;
        form.error = None;
        let text = form.text.trim().to_string();
        Some(match &form.kind {
            FormKind::ResolveWithReason { thread_id, .. } => ThreadOp::Resolve {
                thread_id: thread_id.clone(),
                reason: Some(text).filter(|t| !t.is_empty()),
            },
            FormKind::DismissReview { review_id, .. } => ThreadOp::DismissReview {
                review_id: review_id.clone(),
                message: text,
            },
            FormKind::DeleteComment { comment_id, .. } => ThreadOp::DeleteComment {
                comment_id: comment_id.clone(),
            },
        })
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, action: &mut DiffAction) {
        if let Some(stack) = &self.stack {
            let chain: Vec<String> = stack.chain.iter().map(|n| format!("#{n}")).collect();
            let mut whole = self.whole_stack;
            ui.horizontal(|ui| {
                ui.label("Stacked:").on_hover_text(format!(
                    "{} ← {}",
                    stack.root_base_ref,
                    chain.join(" ← ")
                ));
                ui.radio_value(
                    &mut whole,
                    false,
                    format!("this PR only (vs #{})", stack.parent_number),
                )
                .on_hover_text(
                    "The changes this pull request adds on top of the one it is based on",
                );
                ui.radio_value(
                    &mut whole,
                    true,
                    format!("whole stack (vs {})", stack.root_base_ref),
                )
                .on_hover_text(format!(
                    "Everything {} brings into {} together",
                    chain.join(" + "),
                    stack.root_base_ref
                ));
            });
            if whole != self.whole_stack && !self.loading {
                self.whole_stack = whole;
                *action = DiffAction::Refresh;
            }
        }
        ui.horizontal(|ui| {
            let base = match (&self.stack, self.whole_stack) {
                (Some(s), true) => &s.root_base_ref,
                _ => &self.pr.base_ref,
            };
            ui.label(RichText::new(base).monospace())
                .on_hover_text("base branch");
            ui.label("←");
            ui.label(RichText::new(&self.pr.head_ref).monospace())
                .on_hover_text("head branch");
            ui.label(format!("by {}", self.pr.author));
            if let Some(Ok(d)) = &self.diff {
                ui.separator();
                ui.label(format!("{} files", d.files.len()));
                ui.colored_label(GREEN, format!("+{}", d.additions()));
                ui.colored_label(RED, format!("−{}", d.deletions()));
            }
            ui.separator();
            if ui.button("Expand all").clicked() {
                self.set_all_collapsed(false);
            }
            if ui.button("Collapse all").clicked() {
                self.set_all_collapsed(true);
            }
            if ui
                .add_enabled(!self.loading, egui::Button::new("⟳ Refresh"))
                .clicked()
            {
                *action = DiffAction::Refresh;
            }
            if self.loading {
                ui.spinner();
            }
            ui.separator();
            match &self.threads {
                None => {
                    ui.weak("loading comments…");
                }
                Some(Err(e)) => {
                    ui.colored_label(RED, "comments unavailable")
                        .on_hover_text(e.as_str());
                }
                Some(Ok(t)) => {
                    let open = t.iter().filter(|t| !t.is_resolved).count();
                    if ui
                        .checkbox(
                            &mut self.show_comments,
                            format!("💬 {} threads ({open} unresolved)", t.len()),
                        )
                        .on_hover_text("Show review comments in the diff")
                        .changed()
                    {
                        self.rebuild_rows();
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.hyperlink_to("Open on GitHub", format!("{}/files", self.pr.url));
            });
        });
    }

    /// The agent's verdict, general notes and the submit button.
    fn review_panel(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = &self.draft_error {
            ui.colored_label(RED, format!("Review draft: {e}"));
        }
        let mut dismiss = false;
        if let Some(msg) = &self.submit_message {
            ui.horizontal(|ui| {
                match msg {
                    Ok(url) => {
                        ui.colored_label(GREEN, "Review posted.");
                        if !url.is_empty() {
                            ui.hyperlink_to("Open it on GitHub", url);
                        }
                    }
                    Err(e) => {
                        ui.colored_label(RED, format!("Posting the review failed: {e}"));
                    }
                }
                dismiss = ui.small_button("✕").clicked();
            });
        }
        if dismiss {
            self.submit_message = None;
        }
        let Some(d) = &self.draft else { return };
        let head = self.pr.head_oid.as_str();
        let notes = d.items.iter().filter(|i| i.kind == ItemKind::Note).count();
        let staged: Vec<_> = d
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Comment && i.status != ItemStatus::Posted)
            .collect();
        let included = staged
            .iter()
            .filter(|i| i.status == ItemStatus::Pending)
            .count();
        let general: Vec<String> = d
            .items
            .iter()
            .filter(|i| i.path.is_none())
            .map(|i| i.body.clone())
            .collect();
        let verdict = d.verdict.clone();
        let mut open_submit = false;
        let mut show_agent = self.show_agent;
        egui::Frame::group(ui.style())
            .fill(tint(TEAL, ui.visuals().dark_mode))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Agent review").strong());
                    match &verdict {
                        Some(v) => {
                            let color = match v.kind {
                                VerdictKind::RequestChanges => ORANGE,
                                _ => GREEN,
                            };
                            ui.label("recommends");
                            ui.label(RichText::new(v.kind.label()).strong().color(color));
                            if !head.is_empty() && v.commit != head {
                                ui.colored_label(ORANGE, "(for an older commit)")
                                    .on_hover_text(format!(
                                        "Reviewed {}; the pull request is now at {}",
                                        short(&v.commit),
                                        short(head)
                                    ));
                            }
                        }
                        None => {
                            ui.weak("no verdict yet");
                        }
                    }
                    ui.separator();
                    ui.label(format!(
                        "{notes} notes · {} comments staged ({included} to post)",
                        staged.len()
                    ));
                    ui.checkbox(&mut show_agent, "show in diff")
                        .on_hover_text("Show the agent's notes and staged comments in the diff");
                    if ui
                        .button("Submit review…")
                        .on_hover_text(
                            "Choose the verdict, edit the text and comments, and post the review",
                        )
                        .clicked()
                    {
                        open_submit = true;
                    }
                });
                let text_rows = verdict.as_ref().filter(|v| !v.body.is_empty()).is_some()
                    || !general.is_empty();
                if text_rows {
                    egui::ScrollArea::vertical()
                        .id_salt("agent-review")
                        .max_height(140.0)
                        .show(ui, |ui| {
                            if let Some(v) = verdict.as_ref().filter(|v| !v.body.is_empty()) {
                                ui.label(&v.body);
                            }
                            for g in &general {
                                ui.horizontal_wrapped(|ui| {
                                    ui.colored_label(TEAL, "note:");
                                    ui.label(g);
                                });
                            }
                        });
                }
            });
        if show_agent != self.show_agent {
            self.show_agent = show_agent;
            self.rebuild_rows();
        }
        if open_submit {
            self.open_submit_form();
        }
    }

    /// Open the submit dialog (when there is a draft).
    pub fn open_submit_form(&mut self) {
        let Some(d) = &self.draft else { return };
        let (event, body) = match &d.verdict {
            Some(v) => (
                match v.kind {
                    VerdictKind::Approve | VerdictKind::ApproveWithComment => "APPROVE",
                    VerdictKind::RequestChanges => "REQUEST_CHANGES",
                },
                v.body.clone(),
            ),
            None => ("COMMENT", String::new()),
        };
        let comments = d
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Comment && i.status != ItemStatus::Posted)
            .map(|i| FormComment {
                id: i.id.clone(),
                include: i.status == ItemStatus::Pending,
                location: i.location(),
                body: i.body.clone(),
                item: i.clone(),
            })
            .collect();
        self.submit = Some(SubmitForm {
            event,
            body,
            comments,
            error: None,
            busy: false,
        });
    }

    fn submit_dialog(&mut self, ctx: &egui::Context) -> Option<DiffAction> {
        let id = egui::Id::unique(("submit-review", self.key()));
        let head = self.pr.head_oid.clone();
        let own = self.pr.author_kind == AuthorKind::Viewer;
        let (number, title) = (self.pr.number, self.pr.title.clone());
        let form = self.submit.as_mut()?;
        let mut close = false;
        let mut confirm = false;
        let response = egui::Modal::new(id)
            .show(ctx, |ui| {
                ui.set_width(640.0);
                ui.heading(format!("Review #{number}"));
                ui.label(RichText::new(&title).strong());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.radio_value(&mut form.event, "APPROVE", "Approve");
                    ui.radio_value(&mut form.event, "COMMENT", "Comment");
                    ui.radio_value(&mut form.event, "REQUEST_CHANGES", "Request changes");
                });
                if own && form.event != "COMMENT" {
                    ui.colored_label(
                        ORANGE,
                        "GitHub does not let you approve or request changes on your own pull request.",
                    );
                }
                ui.add(
                    egui::TextEdit::multiline(&mut form.body)
                        .hint_text(if form.event == "APPROVE" {
                            "Review text (optional)"
                        } else {
                            "Review text (required)"
                        })
                        .desired_rows(4)
                        .desired_width(f32::INFINITY),
                );
                if !form.comments.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Line comments").strong());
                    egui::ScrollArea::vertical()
                        .id_salt("submit-comments")
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for c in &mut form.comments {
                                ui.horizontal(|ui| {
                                    ui.checkbox(&mut c.include, RichText::new(&c.location).monospace());
                                    if !head.is_empty() && c.item.commit != head {
                                        ui.colored_label(ORANGE, "older commit").on_hover_text(
                                            "Written for an earlier head commit of the pull request. \
                                             GitHub posts it on that commit, where it may show as outdated.",
                                        );
                                    }
                                });
                                if c.include {
                                    ui.add(
                                        egui::TextEdit::multiline(&mut c.body)
                                            .desired_rows(2)
                                            .desired_width(f32::INFINITY),
                                    );
                                }
                            }
                        });
                }
                if let Some(e) = &form.error {
                    ui.add_space(4.0);
                    ui.colored_label(RED, e);
                }
                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let n = form.comments.iter().filter(|c| c.include).count();
                    let label = match form.event {
                        "APPROVE" => "Approve",
                        "REQUEST_CHANGES" => "Request changes",
                        _ => "Comment",
                    };
                    let label = if n > 0 {
                        format!("{label} with {n} line comment{}", if n == 1 { "" } else { "s" })
                    } else {
                        label.to_string()
                    };
                    if ui
                        .add_enabled(!form.busy, egui::Button::new(label))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui
                        .add_enabled(!form.busy, egui::Button::new("Cancel"))
                        .clicked()
                    {
                        close = true;
                    }
                    if form.busy {
                        ui.spinner();
                    }
                });
            });
        if response.should_close() && !form.busy {
            close = true;
        }
        // Remember which staged comments were left out, so the choice sticks.
        let choices: Vec<(String, bool)> = form
            .comments
            .iter()
            .map(|c| (c.id.clone(), c.include))
            .collect();
        if close {
            self.submit = None;
            self.store_choices(&choices);
            return None;
        }
        if !confirm {
            return None;
        }
        match build_submission(number, &head, form) {
            Ok((sub, ids)) => {
                form.busy = true;
                form.error = None;
                Some(DiffAction::Submit(sub, ids))
            }
            Err(e) => {
                form.error = Some(e);
                None
            }
        }
    }

    /// Save the include / leave out choices of the submit form to the draft.
    fn store_choices(&mut self, choices: &[(String, bool)]) {
        for (id, include) in choices {
            let want = if *include {
                ItemStatus::Pending
            } else {
                ItemStatus::Skipped
            };
            let current = self
                .draft
                .as_ref()
                .and_then(|d| d.items.iter().find(|i| i.id == *id))
                .map(|i| i.status);
            if current.is_some_and(|s| s != want && s != ItemStatus::Posted) {
                self.update_item(id, |i| i.status = want);
            }
        }
    }

    fn file_list(&mut self, ui: &mut egui::Ui) {
        let Some(Ok(diff)) = &self.diff else { return };
        let mut jump = None;
        egui::ScrollArea::vertical()
            .id_salt("files")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (fi, f) in diff.files.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let (letter, color) = status_marker(f);
                        ui.label(RichText::new(letter).monospace().color(color));
                        let r = ui
                            .add(
                                egui::Label::new(RichText::new(f.path()).monospace())
                                    .truncate()
                                    .sense(Sense::click()),
                            )
                            .on_hover_text(file_title(f));
                        if r.clicked() {
                            jump = Some(fi);
                        }
                        let n = self.placement.count_in_file(fi);
                        if n > 0 {
                            ui.colored_label(PURPLE, format!("💬{n}"));
                        }
                    });
                }
            });
        if let Some(fi) = jump {
            self.jump_to_file(fi);
        }
    }

    fn diff_rows(&mut self, ui: &mut egui::Ui) {
        let Some(Ok(diff)) = &self.diff else { return };
        let font = TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.fonts_mut(|f| f.row_height(&font)) + 2.0;
        let spacing = ui.spacing().item_spacing.y;
        let mut area = egui::ScrollArea::both()
            .id_salt("diff")
            .auto_shrink([false, false]);
        if let Some(r) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(r as f32 * (row_h + spacing));
        }
        let mut click = None;
        let pc = PaintCtx {
            diff,
            collapsed: &self.collapsed,
            threads: &self.all,
            wrapped: &self.wrapped,
            open_threads: &self.open_threads,
            placement: &self.placement,
            row_h,
            font: &font,
        };
        let rows = &self.rows;
        area.show_rows(ui, row_h, rows.len(), |ui, range| {
            for row in &rows[range] {
                if let Some(c) = paint_row(ui, &pc, *row) {
                    click = Some(c);
                }
            }
        });
        match click {
            Some(Click::ToggleFile(fi)) => self.toggle(fi),
            Some(Click::ToggleThread(ti)) => self.toggle_thread(ti),
            Some(Click::OpenUrl(url)) => ui.ctx().open_url(egui::OpenUrl::new_tab(url)),
            Some(Click::Op(op)) => self.pending_op = Some(op),
            Some(Click::Form(kind)) => self.open_form(kind),
            Some(Click::AskAgent(kind, fi, hi, li)) => {
                let f = &diff.files[fi];
                let l = &f.hunks[hi].lines[li];
                let path = f.path().to_string();
                let pr = self.pr.number;
                let (r, about) = match l.new_no {
                    // Lines of the pull request's head: the agent can open them.
                    Some(n) => (
                        Some(FileRef {
                            path: path.clone(),
                            start_line: None,
                            line: Some(n),
                        }),
                        format!("About `{path}:{n}` in #{pr}:"),
                    ),
                    None => (
                        Some(FileRef {
                            path: path.clone(),
                            start_line: None,
                            line: None,
                        }),
                        format!(
                            "About line {} of `{path}` as it was before #{pr} (the pull request \
                             removes it):",
                            l.old_no.unwrap_or(0)
                        ),
                    ),
                };
                let message = format!("{about}\n\n```\n{}\n```\n\n", l.text);
                self.pending_ask = Some((kind, r, message));
            }
            Some(Click::ToggleInclude(id)) => {
                let status = self
                    .draft
                    .as_ref()
                    .and_then(|d| d.items.iter().find(|i| i.id == id))
                    .map(|i| i.status);
                let next = match status {
                    Some(ItemStatus::Pending) => Some(ItemStatus::Skipped),
                    Some(ItemStatus::Skipped) => Some(ItemStatus::Pending),
                    _ => None,
                };
                if let Some(next) = next {
                    self.update_item(&id, |i| i.status = next);
                }
            }
            None => {}
        }
    }
}

/// Check the submit form and turn it into a review to post.
fn build_submission(
    number: u64,
    head: &str,
    form: &SubmitForm,
) -> Result<(ReviewSubmission, Vec<String>), String> {
    let body = form.body.trim().to_string();
    if body.is_empty() && form.event != "APPROVE" {
        return Err("This kind of review needs a text.".into());
    }
    let chosen: Vec<&FormComment> = form.comments.iter().filter(|c| c.include).collect();
    if let Some(c) = chosen.iter().find(|c| c.body.trim().is_empty()) {
        return Err(format!("The comment on {} is empty.", c.location));
    }
    // A review is posted on one commit; the comments' lines refer to theirs.
    let mut commits: Vec<&str> = chosen.iter().map(|c| c.item.commit.as_str()).collect();
    commits.sort_unstable();
    commits.dedup();
    let commit = match commits.as_slice() {
        [] => head.to_string(),
        [one] => one.to_string(),
        _ => {
            return Err(
                "The chosen comments were written for different commits of the \
                        pull request; leave out the older ones or have the agent redo them."
                    .into(),
            );
        }
    };
    if commit.is_empty() {
        return Err("The pull request's head commit is unknown; refresh the list.".into());
    }
    let comments = chosen
        .iter()
        .filter_map(|c| {
            Some(SubmitComment {
                path: c.item.path.clone()?,
                line: c.item.line?,
                start_line: c.item.start_line,
                side: c.item.side.api_name(),
                body: c.body.trim().to_string(),
            })
        })
        .collect();
    let ids = chosen.iter().map(|c| c.id.clone()).collect();
    Ok((
        ReviewSubmission {
            number,
            commit,
            event: form.event,
            body,
            comments,
        },
        ids,
    ))
}

/// A draft item on a file as a thread, so it is placed like GitHub's.
fn item_thread(item: &agent::DraftItem, head: &str) -> ReviewThread {
    let who = match item.kind {
        ItemKind::Note => "agent note",
        ItemKind::Comment => "staged comment",
    };
    ReviewThread {
        path: item.path.clone().unwrap_or_default(),
        line: item.line,
        start_line: item.start_line,
        left_side: item.side == agent::Side::Old,
        file_level: item.line.is_none(),
        is_resolved: item.status == ItemStatus::Posted,
        // Line numbers of another commit may not match this diff.
        is_outdated: !head.is_empty() && item.commit != head,
        comments: vec![ReviewComment {
            author: who.to_string(),
            body: item.body.clone(),
            created_at: item.created_at.clone(),
            ..ReviewComment::default()
        }],
        agent: Some(AgentRef {
            id: item.id.clone(),
            kind: item.kind,
            status: item.status,
        }),
        ..ReviewThread::default()
    }
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(8)]
}

fn tint(c: Color32, dark: bool) -> Color32 {
    let a = if dark { 45 } else { 35 };
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

pub fn diff_key(repo: &RepoEntry, number: u64) -> String {
    format!("{}#{}", repo.key(), number)
}

fn status_marker(f: &FileDiff) -> (&'static str, Color32) {
    match f.status {
        FileStatus::Added => ("A", GREEN),
        FileStatus::Deleted => ("D", RED),
        FileStatus::Renamed => ("R", BLUE),
        FileStatus::Modified => ("M", ORANGE),
    }
}

fn file_title(f: &FileDiff) -> String {
    let mut s = match f.status {
        FileStatus::Renamed => format!("{} → {}", f.old_path, f.new_path),
        _ => f.path().to_string(),
    };
    if let Some(m) = &f.mode_change {
        s.push_str(&format!("  (mode {m})"));
    }
    s
}

/// Everything `paint_row` needs besides the row.
struct PaintCtx<'a> {
    diff: &'a Diff,
    collapsed: &'a HashSet<usize>,
    threads: &'a [ReviewThread],
    wrapped: &'a [Vec<Vec<String>>],
    open_threads: &'a HashSet<usize>,
    placement: &'a Placement,
    row_h: f32,
    font: &'a FontId,
}

/// How a thread header describes where the thread is.
fn thread_where(t: &ReviewThread, placed_on_line: bool, show_path: bool) -> String {
    let mut parts = Vec::new();
    if show_path {
        parts.push(t.path.clone());
    }
    if t.file_level {
        parts.push("on the file".to_string());
    } else if let Some(l) = t.line {
        let side = if t.left_side { "old " } else { "" };
        let range = match t.start_line {
            Some(s) if s != l => format!("{side}lines {s}–{l}"),
            _ => format!("{side}line {l}"),
        };
        if placed_on_line {
            parts.push(range);
        } else {
            parts.push(format!("{range}, not in this diff"));
        }
    }
    if t.is_outdated {
        parts.push(if t.agent.is_some() {
            "older commit".to_string()
        } else {
            "outdated".to_string()
        });
    }
    if t.is_resolved {
        parts.push(if t.agent.is_some() {
            "posted".to_string()
        } else {
            "resolved".to_string()
        });
    }
    parts.join(" · ")
}

/// The color of a thread: purple for GitHub's, teal for agent notes, orange
/// for staged comments.
fn thread_color(t: &ReviewThread) -> Color32 {
    match &t.agent {
        None => PURPLE,
        Some(a) if a.kind == ItemKind::Note => TEAL,
        Some(_) => ORANGE,
    }
}

/// Draw one row; returns what a click on it asks for.
fn paint_row(ui: &mut egui::Ui, pc: &PaintCtx, row: Row) -> Option<Click> {
    let (diff, collapsed, row_h, font) = (pc.diff, pc.collapsed, pc.row_h, pc.font);
    let visuals = ui.visuals().clone();
    let text_color = visuals.text_color();
    let weak = visuals.weak_text_color();
    let dark = visuals.dark_mode;

    let mut job = LayoutJob::default();
    let add = |job: &mut LayoutJob, text: &str, color: Color32| {
        job.append(text, 0.0, egui::TextFormat::simple(font.clone(), color));
    };
    let (bg, sense) = match row {
        Row::File(fi) => {
            let f = &diff.files[fi];
            let (letter, color) = status_marker(f);
            let arrow = if collapsed.contains(&fi) {
                "▶"
            } else {
                "▼"
            };
            add(&mut job, &format!("{arrow} "), text_color);
            add(&mut job, &format!("{letter} "), color);
            add(&mut job, &file_title(f), visuals.strong_text_color());
            add(&mut job, &format!("  +{}", f.additions()), GREEN);
            add(&mut job, &format!(" −{}", f.deletions()), RED);
            let n = pc.placement.count_in_file(fi);
            if n > 0 {
                add(&mut job, &format!("  💬{n}"), PURPLE);
            }
            (Some(visuals.widgets.inactive.bg_fill), Sense::click())
        }
        Row::Section(title) => {
            add(&mut job, title, visuals.strong_text_color());
            (Some(visuals.widgets.inactive.bg_fill), Sense::hover())
        }
        Row::Thread(ti) => {
            let t = &pc.threads[ti];
            let color = thread_color(t);
            let arrow = if pc.open_threads.contains(&ti) {
                "▼"
            } else {
                "▶"
            };
            let on_line = pc.placement.at_line.values().any(|v| v.contains(&ti));
            let show_path = pc.placement.elsewhere.contains(&ti);
            add(&mut job, COMMENT_INDENT, weak);
            let faded = t.is_resolved || t.is_outdated;
            let head = match &t.agent {
                None => {
                    let n = t.comments.len();
                    let who = t.comments.first().map(|c| c.author.as_str()).unwrap_or("");
                    let more = if n > 1 {
                        format!(" +{} more", n - 1)
                    } else {
                        String::new()
                    };
                    format!("{arrow} 💬 {who}{more} ")
                }
                Some(a) if a.kind == ItemKind::Note => format!("{arrow} agent note "),
                Some(a) => {
                    let state = match a.status {
                        ItemStatus::Pending => "to post",
                        ItemStatus::Skipped => "left out",
                        ItemStatus::Posted => "posted",
                    };
                    format!("{arrow} staged comment ({state}) ")
                }
            };
            add(&mut job, &head, if faded { weak } else { color });
            add(&mut job, &thread_where(t, on_line, show_path), weak);
            (Some(tint(color, dark)), Sense::click())
        }
        Row::Comment(ti, ci) => {
            let t = &pc.threads[ti];
            let c = &t.comments[ci];
            let color = thread_color(t);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            add(&mut job, COMMENT_INDENT, weak);
            add(&mut job, "│ ", color);
            add(&mut job, &c.author, visuals.strong_text_color());
            add(
                &mut job,
                &format!("  {}", crate::pr_dialog::since(&c.created_at, now)),
                weak,
            );
            if c.is_minimized {
                add(&mut job, "  hidden", ORANGE);
            }
            if let Some(a) = &t.agent {
                let hint = match (a.kind, a.status) {
                    (ItemKind::Comment, ItemStatus::Pending) => "  (click to leave it out)",
                    (ItemKind::Comment, ItemStatus::Skipped) => "  (click to include it)",
                    _ => "",
                };
                add(&mut job, hint, weak);
            }
            (Some(tint(color, dark)), Sense::click())
        }
        Row::Body(ti, ci, li) => {
            let color = thread_color(&pc.threads[ti]);
            add(&mut job, COMMENT_INDENT, weak);
            add(&mut job, "│ ", color);
            add(&mut job, &pc.wrapped[ti][ci][li], text_color);
            (Some(tint(color, dark)), Sense::hover())
        }
        Row::Note(note) => {
            add(&mut job, &format!("    {note}"), weak);
            (None, Sense::hover())
        }
        Row::Hunk(fi, hi) => {
            add(&mut job, &diff.files[fi].hunks[hi].header, BLUE);
            (Some(tint(BLUE, dark)), Sense::hover())
        }
        Row::Line(fi, hi, li) => {
            let l = &diff.files[fi].hunks[hi].lines[li];
            let num = |n: Option<u32>| {
                n.map(|n| format!("{n:>5}"))
                    .unwrap_or_else(|| "     ".into())
            };
            add(
                &mut job,
                &format!("{} {} ", num(l.old_no), num(l.new_no)),
                weak,
            );
            let (marker, bg) = match l.kind {
                LineKind::Added => ("+", Some(tint(GREEN, dark))),
                LineKind::Removed => ("-", Some(tint(RED, dark))),
                LineKind::Context => (" ", None),
                LineKind::NoNewline => ("", None),
            };
            let color = if l.kind == LineKind::NoNewline {
                weak
            } else {
                text_color
            };
            add(
                &mut job,
                &format!("{marker} {}", l.text.replace('\t', "    ")),
                color,
            );
            (bg, Sense::click())
        }
    };

    let galley = ui.painter().layout_job(job);
    let width = (galley.size().x + 8.0).max(ui.available_width());
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, row_h), sense);
    if let Some(bg) = bg {
        ui.painter().rect_filled(rect, 0.0, bg);
    }
    let pos = egui::pos2(rect.left() + 4.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, text_color);

    if let Row::Line(fi, hi, li) = row {
        let line = &diff.files[fi].hunks[hi].lines[li];
        if line.kind == LineKind::NoNewline {
            return None;
        }
        let mut click = None;
        response.context_menu(|ui| {
            if ui.button("Ask an agent about this line…").clicked() {
                click = Some(Click::AskAgent(ConvKind::Question, fi, hi, li));
                ui.close();
            }
            if ui.button("Give an agent a task about this line…").clicked() {
                click = Some(Click::AskAgent(ConvKind::Task, fi, hi, li));
                ui.close();
            }
        });
        return click;
    }
    let clickable = matches!(row, Row::File(_) | Row::Thread(_) | Row::Comment(..));
    if !clickable {
        return None;
    }
    // Comment headers of agent items act on the draft instead of opening a URL.
    let agent = match row {
        Row::Comment(ti, _) => pc.threads[ti].agent.as_ref(),
        _ => None,
    };
    let toggles_include =
        agent.is_some_and(|a| a.kind == ItemKind::Comment && a.status != ItemStatus::Posted);
    if matches!(row, Row::Comment(..)) && agent.is_some() && !toggles_include {
        return None;
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let github = match row {
        Row::Thread(ti) | Row::Comment(ti, _) => pc.threads[ti].agent.is_none(),
        _ => false,
    };
    let response =
        match row {
            Row::Comment(..) if toggles_include => {
                response.on_hover_text("Include this comment in the review, or leave it out")
            }
            Row::Comment(..) => response
                .on_hover_text("Open this comment on GitHub · right-click to delete or hide it"),
            Row::Thread(_) if github => response
                .on_hover_text("Show or hide this thread · right-click to resolve or reopen it"),
            Row::Thread(_) => response.on_hover_text("Show or hide this thread"),
            _ => response,
        };
    if github {
        if let Some(c) = context_menu(&response, pc, row) {
            return Some(c);
        }
    }
    if !response.clicked() {
        return None;
    }
    match row {
        Row::File(fi) => Some(Click::ToggleFile(fi)),
        Row::Thread(ti) => Some(Click::ToggleThread(ti)),
        Row::Comment(ti, ci) => match agent {
            Some(a) => Some(Click::ToggleInclude(a.id.clone())),
            None => Some(Click::OpenUrl(pc.threads[ti].comments[ci].url.clone())),
        },
        _ => None,
    }
}

/// The right-click menu of a GitHub thread or comment row.
fn context_menu(response: &egui::Response, pc: &PaintCtx, row: Row) -> Option<Click> {
    let mut click = None;
    response.context_menu(|ui| {
        let mut pick = |ui: &mut egui::Ui, c: Click| {
            click = Some(c);
            ui.close();
        };
        match row {
            Row::Thread(ti) => {
                let t = &pc.threads[ti];
                let id = t.id.clone();
                if !t.is_resolved {
                    let resolve = ui
                        .add_enabled(t.can_resolve, egui::Button::new("Resolve conversation"))
                        .on_disabled_hover_text("You cannot resolve this conversation");
                    if resolve.clicked() {
                        pick(
                            ui,
                            Click::Op(ThreadOp::Resolve {
                                thread_id: id.clone(),
                                reason: None,
                            }),
                        );
                    }
                    let with = ui
                        .add_enabled(
                            t.can_resolve && t.can_reply,
                            egui::Button::new("Resolve with a reason…"),
                        )
                        .on_disabled_hover_text("You cannot resolve or reply here");
                    if with.clicked() {
                        let place = format!(
                            "{}{}",
                            t.path,
                            t.line.map(|l| format!(":{l}")).unwrap_or_default()
                        );
                        pick(
                            ui,
                            Click::Form(FormKind::ResolveWithReason {
                                thread_id: id,
                                place,
                            }),
                        );
                    }
                } else {
                    let reopen = ui
                        .add_enabled(t.can_unresolve, egui::Button::new("Reopen conversation"))
                        .on_disabled_hover_text("You cannot reopen this conversation");
                    if reopen.clicked() {
                        pick(ui, Click::Op(ThreadOp::Unresolve { thread_id: id }));
                    }
                }
            }
            Row::Comment(ti, ci) => {
                let c = &pc.threads[ti].comments[ci];
                if ui.button("Open on GitHub").clicked() {
                    pick(ui, Click::OpenUrl(c.url.clone()));
                }
                ui.separator();
                if c.is_minimized {
                    let show = ui
                        .add_enabled(c.can_minimize, egui::Button::new("Show hidden comment"))
                        .on_disabled_hover_text("You cannot change this comment");
                    if show.clicked() {
                        pick(
                            ui,
                            Click::Op(ThreadOp::Unhide {
                                comment_id: c.id.clone(),
                            }),
                        );
                    }
                } else if c.can_minimize {
                    ui.menu_button("Hide as", |ui| {
                        for (classifier, label) in HIDE_REASONS {
                            if ui.button(label).clicked() {
                                pick(
                                    ui,
                                    Click::Op(ThreadOp::Hide {
                                        comment_id: c.id.clone(),
                                        classifier,
                                    }),
                                );
                            }
                        }
                    });
                } else {
                    ui.add_enabled(false, egui::Button::new("Hide as"))
                        .on_disabled_hover_text("You cannot hide this comment");
                }
                let delete = ui
                    .add_enabled(c.can_delete, egui::Button::new("Delete comment…"))
                    .on_disabled_hover_text("You can only delete your own comments");
                if delete.clicked() {
                    let preview: String = c.body.chars().take(200).collect();
                    pick(
                        ui,
                        Click::Form(FormKind::DeleteComment {
                            comment_id: c.id.clone(),
                            author: c.author.clone(),
                            preview,
                        }),
                    );
                }
            }
            _ => {}
        }
    });
    click
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(event: &'static str, body: &str, comments: Vec<FormComment>) -> SubmitForm {
        SubmitForm {
            event,
            body: body.into(),
            comments,
            error: None,
            busy: false,
        }
    }

    fn comment(id: &str, commit: &str, include: bool) -> FormComment {
        FormComment {
            id: id.into(),
            include,
            location: "a.rs:3".into(),
            body: "Text".into(),
            item: agent::DraftItem {
                id: id.into(),
                kind: ItemKind::Comment,
                path: Some("a.rs".into()),
                line: Some(3),
                start_line: None,
                side: agent::Side::Old,
                body: "Text".into(),
                commit: commit.into(),
                status: ItemStatus::Pending,
                created_at: String::new(),
            },
        }
    }

    #[test]
    fn builds_submissions() {
        assert!(build_submission(1, "h", &form("COMMENT", " ", vec![])).is_err());
        let (s, ids) = build_submission(1, "h", &form("APPROVE", "", vec![])).unwrap();
        assert_eq!((s.commit.as_str(), s.event), ("h", "APPROVE"));
        assert!(ids.is_empty());

        let f = form(
            "REQUEST_CHANGES",
            "Fix",
            vec![comment("c1", "old", true), comment("c2", "h", false)],
        );
        let (s, ids) = build_submission(1, "h", &f).unwrap();
        // Posted on the commit the chosen comment was written for.
        assert_eq!(s.commit, "old");
        assert_eq!(ids, vec!["c1"]);
        assert_eq!(s.comments[0].side, "LEFT");

        let f = form(
            "COMMENT",
            "x",
            vec![comment("c1", "old", true), comment("c2", "h", true)],
        );
        assert!(build_submission(1, "h", &f).is_err());
    }
}
