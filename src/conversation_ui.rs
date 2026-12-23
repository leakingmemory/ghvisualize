// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Conversations with agents in the main window: asking a question or giving
//! a task (Agent → Ask an agent…), progress and replies or reports as tasks,
//! and the conversation view where the user follows up or dismisses it.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::SystemTime;

use eframe::egui::{self, Color32, RichText};

use crate::conversation::{self, Author, ConvKind, ConvStatus, Conversation, Report};
use crate::copy_ui;
use crate::model::RepoEntry;
use crate::question::{FileRef, Question, QuestionContext};

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const BLUE: Color32 = Color32::from_rgb(90, 140, 220);
const GREEN: Color32 = Color32::from_rgb(60, 170, 80);

pub enum ConversationAction {
    OpenPr(RepoEntry, u64),
}

struct Compose {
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

/// An attached file as shown in the dialogs.
fn attachment(path: &str) -> RichText {
    RichText::new(format!("📎 {path}")).monospace()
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
    /// Open conversations, oldest first.
    pub open: Vec<(PathBuf, Conversation)>,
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

impl ConversationTasks {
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
        self.open = conversation::list()
            .into_iter()
            .filter(|(_, c)| c.status == ConvStatus::Open)
            .collect();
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
            kind,
            title: String::new(),
            to: String::new(),
            message,
            repo,
            pr: pr.map(|n| n.to_string()).unwrap_or_default(),
            refs: refs
                .iter()
                .map(FileRef::display)
                .collect::<Vec<_>>()
                .join(" "),
            files: Vec::new(),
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
                let icon = match c.kind {
                    ConvKind::Question => "💬",
                    ConvKind::Task => "🛠",
                };
                ui.label(
                    RichText::new(format!("{icon} {}", c.id))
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
        let response = egui::Modal::new(egui::Id::unique("ask-agent")).show(ctx, |ui| {
            copy_ui::selectable(ui);
            ui.set_width(620.0);
            ui.heading("Ask an agent");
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
                let label = match f.kind {
                    ConvKind::Question => "Send",
                    ConvKind::Task => "Give task",
                };
                send = ui.button(label).clicked();
                close = ui.button("Cancel").clicked();
            });
        });
        if close || response.should_close() {
            self.compose = None;
            return;
        }
        if !send {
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
            conversation::create(f.kind, &f.title, &f.to, context, &f.message, &f.files)
                .map_err(|e| format!("{e:#}"))
        });
        match result {
            Ok(id) => {
                let kind = f.kind;
                self.compose = None;
                self.scan();
                // A question shows the conversation, waiting for the reply; a
                // task just goes to the task list while the agent works.
                if kind == ConvKind::Question {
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
}
