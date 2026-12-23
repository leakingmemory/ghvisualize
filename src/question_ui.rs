// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Questions from agents in the main window's task list, and the dialog for
//! answering them.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::SystemTime;

use eframe::egui::{self, Color32, RichText};

use crate::copy_ui;
use crate::model::RepoEntry;
use crate::question::{self, FileRef, Question, Status, TextAnswer};

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const PURPLE: Color32 = Color32::from_rgb(150, 110, 230);
/// Lines of a referenced file shown at most.
const MAX_SNIPPET: usize = 40;

pub enum QuestionAction {
    /// Open the pull request a question is about.
    OpenPr(RepoEntry, u64),
}

struct AnswerForm {
    path: PathBuf,
    q: Question,
    repo: Option<RepoEntry>,
    /// Chosen option (single choice).
    choice: Option<usize>,
    /// Chosen options (multiple choice).
    chosen: Vec<bool>,
    text: String,
    /// The referenced lines, read from the clone when the dialog opens.
    snippets: Vec<(FileRef, Result<Vec<(u32, String)>, String>)>,
    error: Option<String>,
}

#[derive(Default)]
pub struct QuestionTasks {
    /// Open questions, oldest first.
    pub open: Vec<(PathBuf, Question)>,
    seen: HashSet<String>,
    scanned_once: bool,
    form: Option<AnswerForm>,
    pub error: Option<String>,
}

impl QuestionTasks {
    /// Re-read the questions. Returns true when a new one arrived (not on
    /// the first scan, so starting the app does not count).
    pub fn scan(&mut self) -> bool {
        self.open = question::list()
            .into_iter()
            .filter(|(_, q)| q.status == Status::Pending)
            .collect();
        let mut new = false;
        for (_, q) in &self.open {
            if self.seen.insert(q.id.clone()) && self.scanned_once {
                new = true;
            }
        }
        self.scanned_once = true;
        // A question withdrawn while its dialog is open closes the dialog.
        if let Some(f) = &self.form {
            if !self.open.iter().any(|(p, _)| *p == f.path) {
                self.form = None;
                self.error = Some("The question was withdrawn or answered elsewhere.".into());
            }
        }
        new
    }

    /// The question's repository, with the clone path from the monitored
    /// list when the question does not name one that exists.
    fn repo_of(q: &Question, monitored: &[RepoEntry]) -> Option<RepoEntry> {
        let c = q.context.as_ref()?;
        let known = monitored.iter().find(|r| {
            r.host.eq_ignore_ascii_case(&c.host)
                && r.owner.eq_ignore_ascii_case(&c.owner)
                && r.name.eq_ignore_ascii_case(&c.name)
        });
        let path = if !c.path.is_empty() && std::path::Path::new(&c.path).is_dir() {
            c.path.clone()
        } else {
            known.map(|r| r.path.clone()).unwrap_or_default()
        };
        Some(RepoEntry {
            path,
            host: c.host.clone(),
            owner: c.owner.clone(),
            name: c.name.clone(),
        })
    }

    /// One row per open question.
    pub fn rows(&mut self, ui: &mut egui::Ui, monitored: &[RepoEntry]) -> Option<QuestionAction> {
        let mut action = None;
        let mut open_form = None;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        for (path, q) in &self.open {
            ui.horizontal(|ui| {
                if ui
                    .button("Answer…")
                    .on_hover_text("Read the question and answer it, or decline")
                    .clicked()
                {
                    open_form = Some((path.clone(), q.clone()));
                }
                ui.label(RichText::new(format!("❓ {}", q.id)).strong().color(PURPLE));
                ui.label(RichText::new(&q.title).strong());
                if let Some(c) = &q.context {
                    let mut about = format!("{}/{}", c.owner, c.name);
                    if let Some(n) = c.pr {
                        about.push_str(&format!(" #{n}"));
                    }
                    let refs: Vec<String> = c.refs.iter().map(FileRef::display).collect();
                    let r = ui.weak(about);
                    if !refs.is_empty() {
                        r.on_hover_text(refs.join("\n"));
                    }
                    if let (Some(n), Some(repo)) = (c.pr, Self::repo_of(q, monitored)) {
                        if ui
                            .small_button("PR")
                            .on_hover_text("Open the pull request")
                            .clicked()
                        {
                            action = Some(QuestionAction::OpenPr(repo, n));
                        }
                    }
                }
                let mut meta = crate::pr_dialog::since(&q.created_at, now);
                if !q.asked_by.is_empty() {
                    meta = format!("{meta} by {}", q.asked_by);
                }
                ui.weak(meta);
            });
        }
        if let Some((path, q)) = open_form {
            let repo = Self::repo_of(&q, monitored);
            let snippets = match (&q.context, &repo) {
                (Some(c), Some(r)) if !r.path.is_empty() => c
                    .refs
                    .iter()
                    .map(|f| {
                        (
                            f.clone(),
                            question::read_lines(&r.path, f, MAX_SNIPPET)
                                .map_err(|e| format!("{e:#}")),
                        )
                    })
                    .collect(),
                (Some(c), _) => c
                    .refs
                    .iter()
                    .map(|f| (f.clone(), Err("the local clone is unknown".to_string())))
                    .collect(),
                _ => Vec::new(),
            };
            self.form = Some(AnswerForm {
                chosen: vec![false; q.options.len()],
                path,
                repo,
                choice: None,
                text: String::new(),
                snippets,
                error: None,
                q,
            });
        }
        action
    }

    /// The answer dialog, when open.
    pub fn dialog(&mut self, ctx: &egui::Context) -> Option<QuestionAction> {
        let form = self.form.as_mut()?;
        let mut action = None;
        let mut close = false;
        let mut submit: Option<Status> = None;
        let response =
            egui::Modal::new(egui::Id::unique(("answer-question", &form.q.id))).show(ctx, |ui| {
                copy_ui::selectable(ui);
                ui.set_width(680.0);
                let q = &form.q;
                copy_ui::label(
                    ui,
                    RichText::new(&q.title).heading(),
                    "Copy title",
                    &q.title,
                );
                let mut meta = format!("{} · asked {}", q.id, q.created_at);
                if !q.asked_by.is_empty() {
                    meta.push_str(&format!(" by {}", q.asked_by));
                }
                ui.horizontal(|ui| {
                    ui.weak(meta);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        copy_ui::button(ui, "Copy the question", &q.body)
                    });
                });
                if let Some(t) = &q.task {
                    ui.weak(format!("Asked while working on your conversation {t}"));
                }
                if !q.note.is_empty() {
                    egui::CollapsingHeader::new("The agent's own note")
                        .id_salt(("question-note", &q.id))
                        .show(ui, |ui| {
                            copy_ui::label(ui, RichText::new(&q.note).weak(), "Copy note", &q.note);
                        });
                }
                if let Some(c) = &q.context {
                    ui.horizontal(|ui| {
                        ui.label(format!("About {}/{}", c.owner, c.name));
                        if let Some(n) = c.pr {
                            let link = ui.link(format!("#{n}"));
                            if let Some(repo) = &form.repo {
                                if link.on_hover_text("Open the pull request").clicked() {
                                    action = Some(QuestionAction::OpenPr(repo.clone(), n));
                                }
                            }
                        }
                    });
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("question-body")
                    .max_height(420.0)
                    .show(ui, |ui| {
                        copy_ui::label(ui, &q.body, "Copy question", &q.body);
                        for (r, lines) in &form.snippets {
                            ui.add_space(6.0);
                            let path = r.display();
                            copy_ui::label(
                                ui,
                                RichText::new(&path).monospace().strong(),
                                "Copy",
                                &path,
                            );
                            match lines {
                                Ok(lines) if lines.is_empty() => {
                                    ui.weak("(the whole file)");
                                }
                                Ok(lines) => {
                                    let text: String = lines
                                        .iter()
                                        .map(|(n, l)| {
                                            format!("{n:>5}  {}\n", l.replace('\t', "    "))
                                        })
                                        .collect();
                                    // Copying all of them leaves out the line numbers.
                                    let code: String =
                                        lines.iter().map(|(_, l)| format!("{l}\n")).collect();
                                    egui::Frame::group(ui.style()).show(ui, |ui| {
                                        copy_ui::label(
                                            ui,
                                            RichText::new(text.trim_end()).monospace(),
                                            "Copy the lines",
                                            &code,
                                        );
                                    });
                                }
                                Err(e) => {
                                    ui.colored_label(RED, e);
                                }
                            }
                        }
                    });
                ui.separator();
                if !q.options.is_empty() {
                    for (i, o) in q.options.iter().enumerate() {
                        let label = RichText::new(&o.label).strong();
                        // The option's own text chooses it when clicked, so it
                        // is copied from its right-click menu.
                        let r = if q.multiple {
                            ui.checkbox(&mut form.chosen[i], label)
                        } else {
                            ui.radio_value(&mut form.choice, Some(i), label)
                        };
                        copy_ui::menu(&r, "Copy option", &o.label);
                        if !o.description.is_empty() {
                            ui.indent(("desc", i), |ui| {
                                copy_ui::label(
                                    ui,
                                    RichText::new(&o.description).weak(),
                                    "Copy",
                                    &o.description,
                                );
                            });
                        }
                    }
                }
                if q.text != TextAnswer::None {
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut form.text)
                            .hint_text(match q.text {
                                TextAnswer::Required => "Your answer (required)",
                                _ => "Your answer (optional; also the reason when declining)",
                            })
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    );
                } else {
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut form.text)
                            .hint_text("Reason, only when declining (optional)")
                            .desired_width(f32::INFINITY),
                    );
                }
                if let Some(e) = &form.error {
                    ui.colored_label(RED, e);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Answer").clicked() {
                        submit = Some(Status::Answered);
                    }
                    if ui
                        .button("Decline")
                        .on_hover_text(
                            "Do not answer; the agent decides itself (the text, if any, is your \
                             reason)",
                        )
                        .clicked()
                    {
                        submit = Some(Status::Declined);
                    }
                    if ui.button("Cancel").on_hover_text("Answer later").clicked() {
                        close = true;
                    }
                });
            });
        if close || response.should_close() {
            self.form = None;
            return action;
        }
        if let Some(status) = submit {
            let choices: Vec<String> = if form.q.multiple {
                form.q
                    .options
                    .iter()
                    .zip(&form.chosen)
                    .filter(|(_, c)| **c)
                    .map(|(o, _)| o.label.clone())
                    .collect()
            } else {
                form.choice
                    .map(|i| vec![form.q.options[i].label.clone()])
                    .unwrap_or_default()
            };
            let checked = match status {
                Status::Answered => form.q.check_answer(&choices, &form.text),
                _ => Ok(()),
            };
            if let Err(e) = checked {
                form.error = Some(e);
                return action;
            }
            // Re-read: the agent may have withdrawn it meanwhile.
            let result = question::update(&form.path, |q| {
                if q.status != Status::Pending {
                    anyhow::bail!("the question is already {}", q.status.name());
                }
                let choices = if status == Status::Answered {
                    choices
                } else {
                    Vec::new()
                };
                q.set_answer(status, choices, &form.text);
                Ok(())
            });
            match result {
                Ok(()) => {
                    self.form = None;
                    self.scan();
                }
                Err(e) => form.error = Some(format!("{e:#}")),
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy_ui::testing::{Harness, copied, part_of};
    use egui::PointerButton::{Primary, Secondary};

    const BODY: &str = "Should the release branch get the fix as well, or only master?";

    /// The answer dialog for a question with two options and the lines it
    /// is about.
    fn answering() -> QuestionTasks {
        let q = Question {
            id: "q4".into(),
            title: "Backport the fix?".into(),
            body: BODY.into(),
            options: vec![
                question::Choice {
                    label: "Backport it (recommended)".into(),
                    description: "Cherry-pick onto release-2.x".into(),
                },
                question::Choice {
                    label: "Master only".into(),
                    description: String::new(),
                },
            ],
            created_at: "2026-12-01T10:00:00Z".into(),
            ..Default::default()
        };
        let lines = vec![
            (10, "fn main() {".into()),
            (11, "\trun();".into()),
            (12, "}".into()),
        ];
        let file = FileRef {
            path: "src/main.rs".into(),
            start_line: Some(10),
            line: Some(12),
        };
        QuestionTasks {
            form: Some(AnswerForm {
                path: PathBuf::from("/nonexistent/q4.json"),
                chosen: vec![false; q.options.len()],
                repo: None,
                choice: None,
                text: String::new(),
                snippets: vec![(file, Ok(lines))],
                error: None,
                q,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn part_of_the_question_is_selected_and_copied() {
        let mut t = answering();
        let mut show = |ctx: &egui::Context| {
            t.dialog(ctx);
        };
        let mut h = Harness::new();
        let (from, to) = part_of(h.find("Should the release", &mut show));
        h.drag(from, to, &mut show);
        let part = h.copy(&mut show).expect("Ctrl+C copies the selection");
        assert!(
            !part.is_empty() && part.len() < BODY.len() && BODY.starts_with(&part),
            "{part:?}"
        );
    }

    #[test]
    fn options_stay_clickable_and_texts_copy_from_their_menus() {
        let mut t = answering();
        let mut show = |ctx: &egui::Context| {
            t.dialog(ctx);
        };
        let mut h = Harness::new();

        let option = h.find("Backport it", &mut show);
        h.click(option.center(), Secondary, &mut show);
        let item = h.find("Copy option", &mut show);
        let outs = h.click(item.center(), Primary, &mut show);
        assert_eq!(copied(&outs).as_deref(), Some("Backport it (recommended)"));

        // The referenced lines copy without their line numbers.
        let code = h.find("run();", &mut show);
        h.click(code.center(), Secondary, &mut show);
        let item = h.find("Copy the lines", &mut show);
        let outs = h.click(item.center(), Primary, &mut show);
        assert_eq!(copied(&outs).as_deref(), Some("fn main() {\n\trun();\n}\n"));

        let button = h.find("📋", &mut show);
        let outs = h.click(button.center(), Primary, &mut show);
        assert_eq!(copied(&outs).as_deref(), Some(BODY));

        // A click on the option's text still chooses it.
        let option = h.find("Backport it", &mut show);
        h.click(option.center(), Primary, &mut show);
        let form = t.form.as_ref().expect("the dialog stays open");
        assert_eq!(form.choice, Some(0));
    }
}
