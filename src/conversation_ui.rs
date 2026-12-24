// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Conversations with agents in the main window: asking a question or giving
//! a task (Agent → Ask an agent…), progress and replies or reports as tasks,
//! the conversation view where the user follows up or dismisses it, and
//! drafts the user sends later.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::SystemTime;

use anyhow::Context as _;
use eframe::egui::{self, Color32, RichText};

use crate::conversation::{self, Author, ConvKind, ConvStatus, Conversation, DraftError, Report};
use crate::copy_ui;
use crate::model::RepoEntry;
use crate::question::{FileRef, Question, QuestionContext};

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const BLUE: Color32 = Color32::from_rgb(90, 140, 220);
const GREEN: Color32 = Color32::from_rgb(60, 170, 80);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);

pub enum ConversationAction {
    OpenPr(RepoEntry, u64),
}

/// The draft a dialog edits, as it was when the dialog opened.
struct Edited {
    path: PathBuf,
    id: String,
    rev: String,
}

struct Compose {
    /// The draft being edited; None for a new message.
    draft: Option<Edited>,
    kind: ConvKind,
    title: String,
    to: String,
    message: String,
    repo: Option<RepoEntry>,
    pr: String,
    refs: String,
    /// Attached files, full paths.
    files: Vec<String>,
    /// The "Attach files…" button was pressed this frame.
    pick: bool,
    error: Option<String>,
}

struct View {
    path: PathBuf,
    id: String,
    follow_up: String,
    files: Vec<String>,
    pick: bool,
    error: Option<String>,
}

/// The open file picker, and which dialog asked for it.
struct Picker {
    for_compose: bool,
    rx: Receiver<Vec<PathBuf>>,
}

/// Where the file picker starts: the screenshots folder if there is one,
/// else the pictures folder, else the home directory.
fn picker_start() -> Option<PathBuf> {
    let dirs = directories::UserDirs::new()?;
    let pictures = dirs.picture_dir().map(PathBuf::from);
    if let Some(p) = &pictures {
        let shots = p.join("Screenshots");
        if shots.is_dir() {
            return Some(shots);
        }
    }
    pictures.or_else(|| Some(dirs.home_dir().to_path_buf()))
}

/// Open the native file picker on a worker thread; the chosen files (full
/// paths, none if cancelled) come back through the receiver.
fn open_picker(ctx: &egui::Context) -> Receiver<Vec<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new().set_title("Attach files");
        if let Some(dir) = picker_start() {
            dialog = dialog.set_directory(dir);
        }
        let files = dialog.pick_files().unwrap_or_default();
        let _ = tx.send(files);
        ctx.request_repaint();
    });
    rx
}

/// The attached files, each with a button to remove it, and the button that
/// opens the picker. Returns true when the picker should open.
fn attachments_ui(ui: &mut egui::Ui, files: &mut Vec<String>, picking: bool) -> bool {
    let mut remove = None;
    for (i, f) in files.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui.small_button("✕").on_hover_text("Remove").clicked() {
                remove = Some(i);
            }
            copy_ui::label(ui, attachment(f), "Copy path", f);
        });
    }
    if let Some(i) = remove {
        files.remove(i);
    }
    ui.add_enabled(!picking, egui::Button::new("📎 Attach files…"))
        .on_hover_text(
            "Pick files or screenshots to send along. The agent gets their full paths and reads \
             them where they are.",
        )
        .clicked()
}

/// The button that sends a message to the agents.
fn send_label(kind: ConvKind) -> &'static str {
    match kind {
        ConvKind::Question => "Send",
        ConvKind::Task => "Give task",
    }
}

fn kind_icon(kind: ConvKind) -> &'static str {
    match kind {
        ConvKind::Question => "💬",
        ConvKind::Task => "🛠",
    }
}

/// An attached file as shown in the dialogs.
fn attachment(path: &str) -> RichText {
    RichText::new(format!("📎 {path}")).monospace()
}

/// Files and lines as the dialog's text field has them.
fn join_refs(refs: &[FileRef]) -> String {
    refs.iter()
        .map(FileRef::display)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Add picked files, as full paths, skipping ones already attached.
fn add_files(files: &mut Vec<String>, picked: Vec<PathBuf>) {
    for p in picked {
        let p = std::path::absolute(&p)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned();
        if !files.contains(&p) {
            files.push(p);
        }
    }
}

#[derive(Default)]
pub struct ConversationTasks {
    /// Where the conversations are; None for the usual directory.
    dir: Option<PathBuf>,
    /// Open conversations, oldest first.
    pub open: Vec<(PathBuf, Conversation)>,
    /// Drafts, oldest first: only the user sees them until they send them.
    pub drafts: Vec<(PathBuf, Conversation)>,
    /// The draft whose deletion waits for confirmation.
    confirm_delete: Option<PathBuf>,
    /// Agent replies already seen, as (id, message count).
    known_replies: HashSet<(String, usize)>,
    scanned_once: bool,
    compose: Option<Compose>,
    view: Option<View>,
    picker: Option<Picker>,
    pub error: Option<String>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// [`ConversationTasks::dir`], or the usual directory.
fn or_usual_dir(dir: &Option<PathBuf>) -> Option<PathBuf> {
    dir.clone().or_else(conversation::conversations_dir)
}

impl ConversationTasks {
    /// With the conversations in `dir`.
    #[cfg(test)]
    pub fn in_dir(dir: PathBuf) -> Self {
        Self {
            dir: Some(dir),
            ..Self::default()
        }
    }

    /// Conversations where an agent replied: tasks for the user.
    pub fn replies(&self) -> usize {
        self.open
            .iter()
            .filter(|(_, c)| c.waiting_for_user())
            .count()
    }

    /// Re-read the conversations. Returns true when an agent replied since
    /// the last scan (not on the first scan).
    pub fn scan(&mut self) -> bool {
        let dir = or_usual_dir(&self.dir).unwrap_or_default();
        self.open = conversation::list_in(&dir)
            .into_iter()
            .filter(|(_, c)| c.status == ConvStatus::Open)
            .collect();
        self.drafts = conversation::drafts_in(&dir);
        let mut new = false;
        for (_, c) in &self.open {
            if c.waiting_for_user()
                && self.known_replies.insert((c.id.clone(), c.messages.len()))
                && self.scanned_once
            {
                new = true;
            }
        }
        self.scanned_once = true;
        new
    }

    pub fn start(&mut self) {
        self.start_with(ConvKind::Question, None, None, Vec::new(), String::new());
    }

    /// Open the dialog filled in, e.g. from a line of a pull request's diff.
    pub fn start_with(
        &mut self,
        kind: ConvKind,
        repo: Option<RepoEntry>,
        pr: Option<u64>,
        refs: Vec<FileRef>,
        message: String,
    ) {
        self.compose = Some(Compose {
            draft: None,
            kind,
            title: String::new(),
            to: String::new(),
            message,
            repo,
            pr: pr.map(|n| n.to_string()).unwrap_or_default(),
            refs: join_refs(&refs),
            files: Vec::new(),
            pick: false,
            error: None,
        });
    }

    /// Open the dialog with a draft in it.
    fn edit_draft(&mut self, path: PathBuf, c: &Conversation) {
        let message = c.last().map(|m| m.body.clone()).unwrap_or_default();
        let context = c.context.as_ref();
        self.compose = Some(Compose {
            draft: Some(Edited {
                path,
                id: c.id.clone(),
                rev: c.rev(),
            }),
            kind: c.kind,
            // A title taken from the message follows the message again.
            title: if c.title == conversation::default_title(&message) {
                String::new()
            } else {
                c.title.clone()
            },
            to: c.to.clone(),
            message,
            repo: context.map(|x| RepoEntry {
                path: x.path.clone(),
                host: x.host.clone(),
                owner: x.owner.clone(),
                name: x.name.clone(),
            }),
            pr: context
                .and_then(|x| x.pr)
                .map(|n| n.to_string())
                .unwrap_or_default(),
            refs: context.map(|x| join_refs(&x.refs)).unwrap_or_default(),
            files: c.last().map(|m| m.attachments.clone()).unwrap_or_default(),
            pick: false,
            error: None,
        });
    }

    fn open_view(&mut self, path: PathBuf, id: String) {
        self.view = Some(View {
            path,
            id,
            follow_up: String::new(),
            files: Vec::new(),
            pick: false,
            error: None,
        });
    }

    fn dismiss(&mut self, path: &PathBuf) {
        let r = conversation::update(path, |c| {
            c.status = ConvStatus::Dismissed;
            Ok(())
        });
        if let Err(e) = r {
            self.error = Some(format!("{e:#}"));
        }
        self.scan();
    }

    /// One row per open conversation: replies first, then those waiting
    /// for an agent.
    pub fn rows(&mut self, ui: &mut egui::Ui) {
        let now = now();
        let mut open = None;
        let mut dismiss = None;
        let mut order: Vec<&(PathBuf, Conversation)> = self.open.iter().collect();
        order.sort_by_key(|(_, c)| !c.waiting_for_user());
        for (path, c) in order {
            let Some(last) = c.last() else { continue };
            ui.horizontal(|ui| {
                let label = match (c.waiting_for_user(), c.report()) {
                    (true, Some(_)) => "Read report",
                    (true, None) => "Read reply",
                    _ => "Open",
                };
                if ui.button(label).clicked() {
                    open = Some((path.clone(), c.id.clone()));
                }
                if ui
                    .small_button("✕")
                    .on_hover_text("Dismiss the conversation")
                    .clicked()
                {
                    dismiss = Some(path.clone());
                }
                ui.label(
                    RichText::new(format!("{} {}", kind_icon(c.kind), c.id))
                        .strong()
                        .color(BLUE),
                );
                ui.label(RichText::new(&c.title).strong());
                let since = |t: &str| crate::pr_dialog::since(t, now);
                if c.waiting_for_user() {
                    let who = if last.name.is_empty() {
                        "an agent".to_string()
                    } else {
                        last.name.clone()
                    };
                    match c.report() {
                        Some(Report::Done) => {
                            ui.colored_label(GREEN, format!("✔ done by {who} {}", since(&last.at)))
                        }
                        Some(Report::Failed) => ui.colored_label(
                            RED,
                            format!("✘ {who} could not do it ({})", since(&last.at)),
                        ),
                        None => {
                            ui.colored_label(GREEN, format!("{who} replied {}", since(&last.at)))
                        }
                    };
                } else {
                    let state = match (&c.taken_by, c.kind, &last.seen_at) {
                        (Some(t), ConvKind::Task, _) => {
                            format!("{} is working on it (took it {})", t.name, since(&t.at))
                        }
                        (Some(t), ConvKind::Question, _) => {
                            format!("{} is on it (took it {})", t.name, since(&t.at))
                        }
                        (None, _, Some(seen)) => format!("seen by an agent {}", since(seen)),
                        (None, ConvKind::Task, None) => "queued; no agent has taken it yet".into(),
                        (None, ConvKind::Question, None) => {
                            "waiting for an agent; not picked up yet".into()
                        }
                    };
                    ui.weak(state);
                }
                if !c.to.is_empty() {
                    ui.weak(format!("for {}", c.to));
                }
            });
        }
        if let Some(p) = dismiss {
            self.dismiss(&p);
        }
        if let Some((p, id)) = open {
            self.open_view(p, id);
        }
    }

    /// One row per draft: edit it, send it or delete it.
    pub fn draft_rows(&mut self, ui: &mut egui::Ui) {
        let now = now();
        let mut edit = None;
        let mut send = None;
        let mut delete = None;
        for (path, c) in &self.drafts {
            ui.horizontal(|ui| {
                if ui
                    .button("Edit…")
                    .on_hover_text("Change the draft: its text, kind, files and the rest")
                    .clicked()
                {
                    edit = Some((path.clone(), c.clone()));
                }
                if ui
                    .button(send_label(c.kind))
                    .on_hover_text("Send the draft: agents see it from now on")
                    .clicked()
                {
                    send = Some((path.clone(), c.rev()));
                }
                if self.confirm_delete.as_ref() == Some(path) {
                    if ui
                        .button(RichText::new("Delete?").color(RED))
                        .on_hover_text("Delete the draft; it was never sent")
                        .clicked()
                    {
                        delete = Some((path.clone(), c.rev()));
                    }
                    if ui.button("Keep").clicked() {
                        self.confirm_delete = None;
                    }
                } else if ui
                    .button("🗑")
                    .on_hover_text("Delete the draft without sending it")
                    .clicked()
                {
                    self.confirm_delete = Some(path.clone());
                }
                ui.label(RichText::new(format!("{} {}", kind_icon(c.kind), c.id)).weak());
                ui.label(RichText::new("DRAFT").strong().color(ORANGE))
                    .on_hover_text("Only you see it until you send it");
                ui.label(&c.title);
                let saved = c.last().map_or(c.created_at.as_str(), |m| m.at.as_str());
                ui.weak(format!(
                    "not sent; saved {}",
                    crate::pr_dialog::since(saved, now)
                ));
                if !c.to.is_empty() {
                    ui.weak(format!("for {}", c.to));
                }
            });
        }
        if let Some((path, c)) = edit {
            self.edit_draft(path, &c);
        }
        let done = match (send, delete) {
            (Some((p, rev)), _) => conversation::activate(&p, &rev),
            (_, Some((p, rev))) => conversation::delete_draft(&p, &rev),
            _ => return,
        };
        self.confirm_delete = None;
        if let Err(e) = done {
            self.error = Some(format!("{e:#}"));
        }
        self.scan();
    }

    /// The compose and conversation dialogs, when open.
    pub fn dialogs(
        &mut self,
        ctx: &egui::Context,
        monitored: &[RepoEntry],
    ) -> Option<ConversationAction> {
        self.collect_picked();
        self.compose_dialog(ctx, monitored);
        // Questions an agent asked you while working on the conversation
        // shown, read each frame so answers show up.
        let asked: Vec<Question> = match &self.view {
            Some(v) => crate::question::list()
                .into_iter()
                .map(|(_, q)| q)
                .filter(|q| q.task.as_deref() == Some(v.id.as_str()))
                .collect(),
            None => Vec::new(),
        };
        let action = self.view_dialog(ctx, monitored, &asked);
        // A dialog asked for the file picker this frame.
        if self.picker.is_none() {
            let want = if self.compose.as_ref().is_some_and(|c| c.pick) {
                Some(true)
            } else if self.view.as_ref().is_some_and(|v| v.pick) {
                Some(false)
            } else {
                None
            };
            if let Some(for_compose) = want {
                self.picker = Some(Picker {
                    for_compose,
                    rx: open_picker(ctx),
                });
            }
        }
        if let Some(c) = self.compose.as_mut() {
            c.pick = false;
        }
        if let Some(v) = self.view.as_mut() {
            v.pick = false;
        }
        action
    }

    /// Hand the files picked in the file picker to the dialog that asked.
    fn collect_picked(&mut self) {
        let Some(p) = &self.picker else {
            return;
        };
        let picked = match p.rx.try_recv() {
            Ok(files) => files,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Vec::new(),
        };
        let for_compose = p.for_compose;
        self.picker = None;
        if for_compose {
            if let Some(c) = self.compose.as_mut() {
                add_files(&mut c.files, picked);
            }
        } else if let Some(v) = self.view.as_mut() {
            add_files(&mut v.files, picked);
        }
    }

    fn compose_dialog(&mut self, ctx: &egui::Context, monitored: &[RepoEntry]) {
        let picking = self.picker.is_some();
        let Some(f) = self.compose.as_mut() else {
            return;
        };
        let mut close = false;
        let mut send = false;
        let mut save = false;
        let response = egui::Modal::new(egui::Id::unique("ask-agent")).show(ctx, |ui| {
            copy_ui::selectable(ui);
            ui.set_width(620.0);
            match &f.draft {
                None => ui.heading("Ask an agent"),
                Some(d) => ui.heading(format!("Draft {} (not sent)", d.id)),
            };
            ui.horizontal(|ui| {
                ui.radio_value(&mut f.kind, ConvKind::Question, "Ask a question")
                    .on_hover_text("The agent replies; the reply becomes a task for you");
                ui.radio_value(&mut f.kind, ConvKind::Task, "Give a task")
                    .on_hover_text(
                        "The agent does the work and reports when it is done; you can carry on \
                         meanwhile",
                    );
            });
            ui.weak(match f.kind {
                ConvKind::Question => {
                    "An agent serving ghvisualize picks this up with `ghvisualize-agent inbox` \
                     and replies; the reply becomes a task."
                }
                ConvKind::Task => {
                    "An agent takes the task and works on it; the task list shows who. Its \
                     report (done or not, with a text) becomes a task for you."
                }
            });
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::multiline(&mut f.message)
                    .hint_text(match f.kind {
                        ConvKind::Question => "Your question",
                        ConvKind::Task => "What should the agent do?",
                    })
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            egui::Grid::new("ask-agent-grid")
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Title");
                    ui.add(
                        egui::TextEdit::singleline(&mut f.title)
                            .hint_text("optional; the first line by default")
                            .desired_width(400.0),
                    );
                    ui.end_row();
                    ui.label("For agent");
                    ui.add(
                        egui::TextEdit::singleline(&mut f.to)
                            .hint_text("optional; any agent by default")
                            .desired_width(400.0),
                    );
                    ui.end_row();
                    ui.label("Repository");
                    let selected = f
                        .repo
                        .as_ref()
                        .map(|r| r.display_name())
                        .unwrap_or_else(|| "(none)".to_string());
                    // A pre-filled repository that is not monitored is a
                    // choice too.
                    let mut choices: Vec<RepoEntry> = monitored.to_vec();
                    if let Some(r) = &f.repo {
                        if !choices.iter().any(|c| c.key() == r.key()) {
                            choices.push(r.clone());
                        }
                    }
                    egui::ComboBox::from_id_salt("ask-agent-repo")
                        .selected_text(selected)
                        .width(400.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut f.repo, None, "(none)");
                            for r in choices {
                                let name = r.display_name();
                                ui.selectable_value(&mut f.repo, Some(r), name);
                            }
                        });
                    ui.end_row();
                    if f.repo.is_some() {
                        ui.label("Pull request");
                        ui.add(
                            egui::TextEdit::singleline(&mut f.pr)
                                .hint_text("optional number")
                                .desired_width(120.0),
                        );
                        ui.end_row();
                        ui.label("Files");
                        ui.add(
                            egui::TextEdit::singleline(&mut f.refs)
                                .hint_text("optional: src/a.rs:10-20 src/b.rs")
                                .desired_width(400.0),
                        );
                        ui.end_row();
                    }
                });
            ui.add_space(4.0);
            f.pick = attachments_ui(ui, &mut f.files, picking);
            if let Some(e) = &f.error {
                ui.colored_label(RED, e);
            }
            ui.separator();
            ui.horizontal(|ui| {
                send = ui.button(send_label(f.kind)).clicked();
                save = ui
                    .button(match &f.draft {
                        None => "Save as draft",
                        Some(_) => "Save draft",
                    })
                    .on_hover_text(
                        "Keep it for later. Agents do not see a draft; edit, send or delete it in \
                         the task list, or on a paired phone.",
                    )
                    .clicked();
                close = ui.button("Cancel").clicked();
            });
        });
        if close || response.should_close() {
            self.compose = None;
            return;
        }
        if !send && !save {
            return;
        }
        let built = (|| -> Result<Option<QuestionContext>, String> {
            if f.message.trim().is_empty() {
                return Err("Write a message first.".into());
            }
            let Some(repo) = &f.repo else {
                return Ok(None);
            };
            let pr = match f.pr.trim().trim_start_matches('#') {
                "" => None,
                n => Some(
                    n.parse::<u64>()
                        .map_err(|_| format!("{n:?} is not a pull request number."))?,
                ),
            };
            let refs = f
                .refs
                .split([' ', ','])
                .filter(|s| !s.trim().is_empty())
                .map(|s| FileRef::parse(s).map_err(|e| format!("{e:#}")))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Some(QuestionContext {
                host: repo.host.clone(),
                owner: repo.owner.clone(),
                name: repo.name.clone(),
                path: repo.path.clone(),
                pr,
                refs,
            }))
        })();
        let result = built.and_then(|context| {
            let stored = || -> anyhow::Result<String> {
                let mut new =
                    Conversation::compose(f.kind, &f.title, &f.to, context, &f.message, &f.files)?;
                match &f.draft {
                    Some(d) => conversation::update_draft(&d.path, &d.rev, |c| {
                        c.rewrite(new);
                        if send {
                            c.activate();
                        }
                        Ok(c.id.clone())
                    }),
                    None => {
                        if save {
                            new.status = ConvStatus::Draft;
                        }
                        let dir = or_usual_dir(&self.dir)
                            .context("no data directory for conversations")?;
                        conversation::add_new(&dir, new)
                    }
                }
            };
            stored().map_err(|e| {
                // Changed on a phone, say: neither version replaces the other.
                if e.is::<DraftError>() {
                    f.draft = None;
                    return format!(
                        "{e:#}. This text is a new message now: send it, save it as another \
                         draft, or cancel."
                    );
                }
                format!("{e:#}")
            })
        });
        match result {
            Ok(id) => {
                let kind = f.kind;
                self.compose = None;
                self.scan();
                // A question shows the conversation, waiting for the reply; a
                // task just goes to the task list while the agent works.
                if send && kind == ConvKind::Question {
                    if let Some((p, _)) = self.open.iter().find(|(_, c)| c.id == id) {
                        let p = p.clone();
                        self.open_view(p, id);
                    }
                }
            }
            Err(e) => f.error = Some(e),
        }
    }

    fn view_dialog(
        &mut self,
        ctx: &egui::Context,
        monitored: &[RepoEntry],
        asked: &[Question],
    ) -> Option<ConversationAction> {
        let picking = self.picker.is_some();
        let v = self.view.as_mut()?;
        // Shown from the file, so replies appear while the dialog is open.
        let Some(c) = self
            .open
            .iter()
            .find(|(p, _)| *p == v.path)
            .map(|(_, c)| c.clone())
        else {
            self.view = None;
            return None;
        };
        let now = now();
        let mut action = None;
        let mut close = false;
        let mut send = false;
        let mut dismiss = false;
        let response =
            egui::Modal::new(egui::Id::unique(("conversation", &v.id))).show(ctx, |ui| {
                copy_ui::selectable(ui);
                ui.set_width(680.0);
                copy_ui::label(
                    ui,
                    RichText::new(&c.title).heading(),
                    "Copy title",
                    &c.title,
                );
                ui.horizontal(|ui| {
                    ui.weak(match c.kind {
                        ConvKind::Question => "Question",
                        ConvKind::Task => "Task",
                    });
                    ui.weak(&c.id);
                    if let Some(t) = &c.taken_by {
                        ui.weak(format!(
                            "taken by {} {}",
                            t.name,
                            crate::pr_dialog::since(&t.at, now)
                        ));
                    }
                    if !c.to.is_empty() {
                        ui.weak(format!("for {}", c.to));
                    }
                    if let Some(ctx) = &c.context {
                        ui.weak(format!("about {}/{}", ctx.owner, ctx.name));
                        if let Some(n) = ctx.pr {
                            let repo = monitored
                                .iter()
                                .find(|r| {
                                    r.host.eq_ignore_ascii_case(&ctx.host)
                                        && r.owner.eq_ignore_ascii_case(&ctx.owner)
                                        && r.name.eq_ignore_ascii_case(&ctx.name)
                                })
                                .cloned()
                                .unwrap_or(RepoEntry {
                                    path: ctx.path.clone(),
                                    host: ctx.host.clone(),
                                    owner: ctx.owner.clone(),
                                    name: ctx.name.clone(),
                                });
                            if ui.link(format!("#{n}")).clicked() {
                                action = Some(ConversationAction::OpenPr(repo, n));
                            }
                        }
                        for r in &ctx.refs {
                            let r = r.display();
                            copy_ui::label(ui, RichText::new(&r).monospace(), "Copy", &r);
                        }
                    }
                });
                // Questions an agent asked you while working on this.
                for q in asked {
                    let state = match (&q.answer, q.status) {
                        (Some(a), _) if !a.choices.is_empty() => {
                            format!("{}: {}", q.status.name(), a.choices.join(", "))
                        }
                        (_, s) => s.name().to_string(),
                    };
                    ui.weak(format!("Question {} ({state}): {}", q.id, q.title));
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("conversation-messages")
                    .max_height(420.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for m in &c.messages {
                            let (who, color) = match m.from {
                                Author::User => ("You".to_string(), BLUE),
                                Author::Agent if m.name.is_empty() => ("Agent".to_string(), GREEN),
                                Author::Agent => (m.name.clone(), GREEN),
                            };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(who).strong().color(color));
                                match m.report {
                                    Some(Report::Done) => {
                                        ui.colored_label(GREEN, "✔ reports the task done");
                                    }
                                    Some(Report::Failed) => {
                                        ui.colored_label(RED, "✘ reports it could not be done");
                                    }
                                    None => {}
                                }
                                ui.weak(crate::pr_dialog::since(&m.at, now));
                                if m.from == Author::User {
                                    match &m.seen_at {
                                        Some(t) => ui.weak(format!(
                                            "· seen {}",
                                            crate::pr_dialog::since(t, now)
                                        )),
                                        None => ui.weak("· not seen yet"),
                                    };
                                }
                                if !m.body.is_empty() {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| copy_ui::button(ui, "Copy the message", &m.body),
                                    );
                                }
                            });
                            if !m.body.is_empty() || !m.attachments.is_empty() {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if !m.body.is_empty() {
                                        copy_ui::label(ui, &m.body, "Copy message", &m.body);
                                    }
                                    for a in &m.attachments {
                                        copy_ui::label(ui, attachment(a), "Copy path", a);
                                    }
                                });
                            }
                            ui.add_space(4.0);
                        }
                        if c.waiting_for_agent() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.weak(match (c.kind, &c.taken_by) {
                                    (ConvKind::Task, Some(_)) => "The agent is working on it…",
                                    (ConvKind::Task, None) => "Waiting for an agent to take it…",
                                    (ConvKind::Question, _) => "Waiting for an agent to reply…",
                                });
                            });
                        }
                    });
                ui.separator();
                ui.add(
                    egui::TextEdit::multiline(&mut v.follow_up)
                        .hint_text(match c.kind {
                            ConvKind::Question => "Ask further…",
                            ConvKind::Task => "Further instructions (sends the task back)…",
                        })
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                v.pick = attachments_ui(ui, &mut v.files, picking);
                if let Some(e) = &v.error {
                    ui.colored_label(RED, e);
                }
                ui.horizontal(|ui| {
                    let can_send = !v.follow_up.trim().is_empty() || !v.files.is_empty();
                    send = ui
                        .add_enabled(can_send, egui::Button::new("Send"))
                        .clicked();
                    dismiss = ui
                        .button("Dismiss")
                        .on_hover_text("Close the conversation; agents leave it alone")
                        .clicked();
                    close = ui
                        .button("Close")
                        .on_hover_text("Keep it open for later")
                        .clicked();
                });
            });
        if dismiss {
            let path = v.path.clone();
            self.view = None;
            self.dismiss(&path);
            return action;
        }
        if close || response.should_close() {
            self.view = None;
            return action;
        }
        if send {
            let text = v.follow_up.clone();
            let files = v.files.clone();
            let r = conversation::update(&v.path, |c| {
                c.add_with_files(&text, &files);
                Ok(())
            });
            match r {
                Ok(()) => {
                    v.follow_up.clear();
                    v.files.clear();
                    v.error = None;
                    self.scan();
                }
                Err(e) => v.error = Some(format!("{e:#}")),
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Message;
    use crate::copy_ui::testing::{Harness, copied, part_of};
    use egui::PointerButton::{Primary, Secondary};

    const REPLY: &str = "The build is fixed now; the log is in target/build.log.";
    const SHOT: &str = "/home/u/Pictures/Screenshots/build.png";

    /// A task with the user's message (only a screenshot) and the agent's
    /// report, shown in the conversation dialog.
    fn viewing() -> ConversationTasks {
        let message = |from, body: &str, attachments: Vec<String>| Message {
            from,
            name: String::new(),
            body: body.into(),
            at: "2026-12-01T10:00:00Z".into(),
            seen_at: None,
            report: None,
            attachments,
        };
        let c = Conversation {
            id: "t7".into(),
            title: "Fix the build".into(),
            kind: ConvKind::Task,
            messages: vec![
                message(Author::User, "", vec![SHOT.into()]),
                message(Author::Agent, REPLY, Vec::new()),
            ],
            created_at: "2026-12-01T10:00:00Z".into(),
            ..Default::default()
        };
        let path = PathBuf::from("/nonexistent/t7.json");
        let mut t = ConversationTasks {
            open: vec![(path.clone(), c)],
            ..Default::default()
        };
        t.open_view(path, "t7".into());
        t
    }

    #[test]
    fn part_of_a_message_is_selected_and_copied() {
        let mut t = viewing();
        let mut show = |ctx: &egui::Context| {
            t.view_dialog(ctx, &[], &[]);
        };
        let mut h = Harness::new();
        let (from, to) = part_of(h.find("The build is fixed", &mut show));
        h.drag(from, to, &mut show);
        let part = h.copy(&mut show).expect("Ctrl+C copies the selection");
        assert!(
            !part.is_empty() && part.len() < REPLY.len() && REPLY.starts_with(&part),
            "{part:?}"
        );
    }

    #[test]
    fn a_message_and_a_path_copy_from_their_menus_and_button() {
        let mut t = viewing();
        let mut show = |ctx: &egui::Context| {
            t.view_dialog(ctx, &[], &[]);
        };
        let mut h = Harness::new();

        let body = h.find("The build is fixed", &mut show);
        h.click(body.center(), Secondary, &mut show);
        let item = h.find("Copy message", &mut show);
        let outs = h.click(item.center(), Primary, &mut show);
        assert_eq!(copied(&outs).as_deref(), Some(REPLY));

        let path = h.find(SHOT, &mut show);
        h.click(path.center(), Secondary, &mut show);
        let item = h.find("Copy path", &mut show);
        let outs = h.click(item.center(), Primary, &mut show);
        assert_eq!(copied(&outs).as_deref(), Some(SHOT));

        // Only the agent's message has text, so one button.
        let button = h.find("📋", &mut show);
        let outs = h.click(button.center(), Primary, &mut show);
        assert_eq!(copied(&outs).as_deref(), Some(REPLY));

        // Copying left the dialog open.
        assert!(t.view.is_some());
    }

    /// A directory for conversations, deleted at the end of the test.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("ghvisualize-ui-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        /// A draft from long ago, as `t1`.
        fn add_draft(&self, kind: ConvKind) -> ConversationTasks {
            let mut c = Conversation::compose(kind, "", "", None, "Check the logs", &[]).unwrap();
            c.status = ConvStatus::Draft;
            c.created_at = "2026-01-01T00:00:00Z".into();
            c.messages[0].at = c.created_at.clone();
            conversation::add_new(&self.0, c).unwrap();
            let mut t = ConversationTasks::in_dir(self.0.clone());
            t.scan();
            assert_eq!((t.open.len(), t.drafts.len()), (0, 1));
            t
        }

        fn t1(&self) -> Conversation {
            conversation::load(&self.0.join("t1.json"))
                .unwrap()
                .expect("t1.json")
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The task list's rows for conversations, in a window.
    fn rows(t: &mut ConversationTasks) -> impl FnMut(&egui::Context) + '_ {
        |ctx| {
            egui::Window::new("list")
                .default_width(1000.0)
                .show(ctx, |ui| {
                    t.rows(ui);
                    t.draft_rows(ui);
                });
        }
    }

    fn compose(t: &mut ConversationTasks) -> impl FnMut(&egui::Context) + '_ {
        |ctx| t.compose_dialog(ctx, &[])
    }

    fn click(h: &mut Harness, text: &str, show: &mut dyn FnMut(&egui::Context)) {
        let at = h.find(text, show).center();
        h.click(at, Primary, show);
    }

    #[test]
    fn a_task_is_saved_as_a_draft_edited_and_sent() {
        let dir = Dir::new("draft-edit");
        let mut t = ConversationTasks::in_dir(dir.0.clone());
        let repo = RepoEntry {
            path: "/src/app".into(),
            host: "github.com".into(),
            owner: "o".into(),
            name: "app".into(),
        };
        // As from a line of a pull request's diff, with two files attached.
        t.start_with(
            ConvKind::Task,
            Some(repo),
            Some(42),
            vec![FileRef::parse("src/net.rs:80-95").unwrap()],
            "Split the lock".into(),
        );
        t.compose.as_mut().unwrap().files = vec!["/a/one.png".into(), "/a/two.log".into()];
        let mut h = Harness::new();
        click(&mut h, "Save as draft", &mut compose(&mut t));
        assert!(t.compose.is_none() && t.view.is_none());
        assert_eq!((t.open.len(), t.drafts.len(), t.replies()), (0, 1, 0));
        let c = dir.t1();
        assert_eq!((c.status, c.kind), (ConvStatus::Draft, ConvKind::Task));
        assert_eq!(c.messages[0].attachments, ["/a/one.png", "/a/two.log"]);
        let context = c.context.clone().unwrap();
        assert_eq!((context.path.as_str(), context.pr), ("/src/app", Some(42)));
        assert_eq!(context.refs[0].display(), "src/net.rs:80-95");

        // Edit it from its row: another kind, one file less, another text.
        click(&mut h, "Edit…", &mut rows(&mut t));
        h.find("Draft t1 (not sent)", &mut compose(&mut t));
        click(&mut h, "Ask a question", &mut compose(&mut t));
        click(&mut h, "✕", &mut compose(&mut t));
        let left = t.compose.as_ref().unwrap().files.clone();
        assert_eq!(left.len(), 1);
        click(&mut h, "Split the lock", &mut compose(&mut t));
        let select_all = egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        h.run(vec![select_all], &mut compose(&mut t));
        h.run(
            vec![egui::Event::Text("Is the lock needed?".into())],
            &mut compose(&mut t),
        );
        click(&mut h, "Save draft", &mut compose(&mut t));
        assert!(t.compose.is_none() && t.view.is_none());
        let c = dir.t1();
        assert_eq!((c.status, c.kind), (ConvStatus::Draft, ConvKind::Question));
        assert_eq!(c.messages.len(), 1);
        assert_eq!(c.messages[0].body, "Is the lock needed?");
        assert_eq!(c.title, "Is the lock needed?");
        assert_eq!(c.messages[0].attachments, left);
        assert_eq!(c.context, Some(context));

        // Sending it from the dialog shows the question, like a new one.
        click(&mut h, "Edit…", &mut rows(&mut t));
        click(&mut h, "Send", &mut compose(&mut t));
        assert!(t.compose.is_none());
        assert_eq!(t.view.as_ref().map(|v| v.id.as_str()), Some("t1"));
        assert_eq!((t.open.len(), t.drafts.len()), (1, 0));
        assert!(dir.t1().waiting_for_agent());
    }

    /// The dialog and the list do not overwrite, send or delete what a phone
    /// made of the draft meanwhile.
    #[test]
    fn a_draft_changed_elsewhere_is_not_overwritten() {
        let dir = Dir::new("draft-elsewhere");
        let mut t = dir.add_draft(ConvKind::Task);
        let mut h = Harness::new();
        click(&mut h, "Edit…", &mut rows(&mut t));
        let path = dir.0.join("t1.json");
        conversation::update_draft(&path, &dir.t1().rev(), |c| {
            c.edit(ConvKind::Task, "From the phone");
            Ok(())
        })
        .unwrap();
        // The list still shows the version before that.
        click(&mut h, "Give task", &mut rows(&mut t));
        assert_eq!(t.error.take().unwrap(), "the draft was changed meanwhile");
        assert_eq!(dir.t1().status, ConvStatus::Draft);

        click(&mut h, "Save draft", &mut compose(&mut t));
        h.find("the draft was changed meanwhile", &mut compose(&mut t));
        assert_eq!(dir.t1().messages[0].body, "From the phone");
        // What was written is not lost: it can become a draft of its own.
        click(&mut h, "Save as draft", &mut compose(&mut t));
        assert!(t.compose.is_none());
        let texts: Vec<&str> = t.drafts.iter().map(|(_, c)| c.title.as_str()).collect();
        assert_eq!(texts, ["From the phone", "Check the logs"]);
    }

    #[test]
    fn a_draft_is_marked_and_sent_from_its_row() {
        let dir = Dir::new("draft-send");
        let mut t = dir.add_draft(ConvKind::Task);
        let mut h = Harness::new();
        h.find("DRAFT", &mut rows(&mut t));
        h.find("Check the logs", &mut rows(&mut t));
        h.find("not sent; saved", &mut rows(&mut t));
        click(&mut h, "Give task", &mut rows(&mut t));
        assert_eq!(t.error, None);
        assert_eq!((t.open.len(), t.drafts.len()), (1, 0));
        let c = dir.t1();
        assert!(c.waiting_for_agent());
        assert!(c.created_at.as_str() > "2026-01-01T00:00:00Z");
        h.find("queued; no agent has taken it yet", &mut rows(&mut t));
    }

    #[test]
    fn a_draft_is_deleted_after_a_confirmation() {
        let dir = Dir::new("draft-delete");
        let mut t = dir.add_draft(ConvKind::Question);
        let mut h = Harness::new();
        click(&mut h, "🗑", &mut rows(&mut t));
        assert_eq!(dir.t1().status, ConvStatus::Draft);
        click(&mut h, "Keep", &mut rows(&mut t));
        assert_eq!(dir.t1().status, ConvStatus::Draft);
        click(&mut h, "🗑", &mut rows(&mut t));
        click(&mut h, "Delete?", &mut rows(&mut t));
        assert_eq!(t.error, None);
        assert!(t.open.is_empty() && t.drafts.is_empty());
        assert!(!dir.0.join("t1.json").exists());
    }
}
