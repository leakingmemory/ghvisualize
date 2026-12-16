//! Window showing the diff of one pull request.

use std::collections::HashSet;

use eframe::egui::{self, Color32, FontId, RichText, Sense, TextStyle, text::LayoutJob};

use crate::diff::{Diff, FileDiff, FileStatus, LineKind};
use crate::model::{PullRequest, RepoEntry};
use crate::stack::StackContext;

const GREEN: Color32 = Color32::from_rgb(60, 170, 80);
const RED: Color32 = Color32::from_rgb(220, 60, 60);
const BLUE: Color32 = Color32::from_rgb(90, 140, 220);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);

/// One fixed-height row of the flattened diff, so only visible rows are drawn.
#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Note(&'static str),
    Hunk(usize, usize),
    Line(usize, usize, usize),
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
}

pub enum DiffAction {
    None,
    Refresh,
}

impl DiffWindow {
    pub fn new(repo: RepoEntry, pr: PullRequest, stack: Option<StackContext>) -> Self {
        Self {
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

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(Ok(diff)) = &self.diff else { return };
        for (fi, f) in diff.files.iter().enumerate() {
            self.rows.push(Row::File(fi));
            if self.collapsed.contains(&fi) {
                continue;
            }
            if f.binary {
                self.rows.push(Row::Note("Binary file not shown"));
            } else if f.hunks.is_empty() {
                let note = match (f.status, &f.mode_change) {
                    (FileStatus::Renamed, _) => "Renamed without changes",
                    (_, Some(_)) => "File mode changed",
                    _ => "No content changes",
                };
                self.rows.push(Row::Note(note));
            }
            for (hi, h) in f.hunks.iter().enumerate() {
                self.rows.push(Row::Hunk(fi, hi));
                self.rows
                    .extend((0..h.lines.len()).map(|li| Row::Line(fi, hi, li)));
            }
        }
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
        action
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
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.hyperlink_to("Open on GitHub", format!("{}/files", self.pr.url));
            });
        });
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
        let mut toggle = None;
        let rows = &self.rows;
        let collapsed = &self.collapsed;
        area.show_rows(ui, row_h, rows.len(), |ui, range| {
            for row in &rows[range] {
                if let Some(fi) = paint_row(ui, diff, collapsed, *row, row_h, &font) {
                    toggle = Some(fi);
                }
            }
        });
        if let Some(fi) = toggle {
            self.toggle(fi);
        }
    }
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

/// Draw one row; returns the file index when a file header was clicked.
fn paint_row(
    ui: &mut egui::Ui,
    diff: &Diff,
    collapsed: &HashSet<usize>,
    row: Row,
    row_h: f32,
    font: &FontId,
) -> Option<usize> {
    let visuals = ui.visuals().clone();
    let text_color = visuals.text_color();
    let weak = visuals.weak_text_color();
    let dark = visuals.dark_mode;
    let tint = |c: Color32| {
        let a = if dark { 45 } else { 35 };
        Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
    };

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
            (Some(visuals.widgets.inactive.bg_fill), Sense::click())
        }
        Row::Note(note) => {
            add(&mut job, &format!("    {note}"), weak);
            (None, Sense::hover())
        }
        Row::Hunk(fi, hi) => {
            add(&mut job, &diff.files[fi].hunks[hi].header, BLUE);
            (Some(tint(BLUE)), Sense::hover())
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
                LineKind::Added => ("+", Some(tint(GREEN))),
                LineKind::Removed => ("-", Some(tint(RED))),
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
            (bg, Sense::hover())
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

    match row {
        Row::File(fi) if response.clicked() => Some(fi),
        Row::File(_) => {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
            None
        }
        _ => None,
    }
}
