//! Window showing the diff of one pull request.

use std::collections::HashSet;

use eframe::egui::{self, Color32, FontId, RichText, Sense, TextStyle, text::LayoutJob};

use crate::diff::{Diff, FileDiff, FileStatus, LineKind};
use crate::model::{PullRequest, RepoEntry, ReviewThread};
use crate::review::{self, Placement};
use crate::stack::StackContext;

const GREEN: Color32 = Color32::from_rgb(60, 170, 80);
const RED: Color32 = Color32::from_rgb(220, 60, 60);
const BLUE: Color32 = Color32::from_rgb(90, 140, 220);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const PURPLE: Color32 = Color32::from_rgb(150, 110, 230);
/// Comment text is wrapped at this many characters.
const COMMENT_WIDTH: usize = 100;
/// Comment rows start under the code, past the two line-number columns.
const COMMENT_INDENT: &str = "            ";

/// One fixed-height row of the flattened diff, so only visible rows are drawn.
#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Note(&'static str),
    Hunk(usize, usize),
    Line(usize, usize, usize),
    /// A heading above threads on files that are not in the diff.
    Section(&'static str),
    /// A review thread's header (click to open or close it).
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
    /// Review comment threads; None while loading.
    threads: Option<Result<Vec<ReviewThread>, String>>,
    /// Each thread's comments, wrapped into lines.
    wrapped: Vec<Vec<Vec<String>>>,
    /// Threads shown open (unresolved, current ones start open).
    open_threads: HashSet<usize>,
    placement: Placement,
    show_comments: bool,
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
            threads: None,
            wrapped: Vec::new(),
            open_threads: HashSet::new(),
            placement: Placement::default(),
            show_comments: true,
        }
    }

    pub fn set_threads(&mut self, result: Result<Vec<ReviewThread>, String>) {
        if let Ok(threads) = &result {
            self.wrapped = threads
                .iter()
                .map(|t| {
                    t.comments
                        .iter()
                        .map(|c| review::wrap(&c.body, COMMENT_WIDTH))
                        .collect()
                })
                .collect();
            self.open_threads = (0..threads.len())
                .filter(|&i| !threads[i].is_resolved && !threads[i].is_outdated)
                .collect();
        }
        self.threads = Some(result);
        self.rebuild_rows();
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
        let threads: &[ReviewThread] = match &self.threads {
            Some(Ok(t)) if self.show_comments => t,
            _ => &[],
        };
        self.placement = review::place(diff, threads, self.whole_stack);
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
        if !self.open_threads.remove(&ti) {
            self.open_threads.insert(ti);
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
        let threads: &[ReviewThread] = match &self.threads {
            Some(Ok(t)) => t,
            _ => &[],
        };
        let pc = PaintCtx {
            diff,
            collapsed: &self.collapsed,
            threads,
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
            None => {}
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
        parts.push("outdated".to_string());
    }
    if t.is_resolved {
        parts.push("resolved".to_string());
    }
    parts.join(" · ")
}

/// Draw one row; returns what a click on it asks for.
fn paint_row(ui: &mut egui::Ui, pc: &PaintCtx, row: Row) -> Option<Click> {
    let (diff, collapsed, row_h, font) = (pc.diff, pc.collapsed, pc.row_h, pc.font);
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
            let arrow = if pc.open_threads.contains(&ti) {
                "▼"
            } else {
                "▶"
            };
            let on_line = pc.placement.at_line.values().any(|v| v.contains(&ti));
            let show_path = pc.placement.elsewhere.contains(&ti);
            let n = t.comments.len();
            let who = t.comments.first().map(|c| c.author.as_str()).unwrap_or("");
            add(&mut job, COMMENT_INDENT, weak);
            add(
                &mut job,
                &format!(
                    "{arrow} 💬 {who}{} ",
                    if n > 1 {
                        format!(" +{} more", n - 1)
                    } else {
                        String::new()
                    }
                ),
                if t.is_resolved || t.is_outdated {
                    weak
                } else {
                    PURPLE
                },
            );
            add(&mut job, &thread_where(t, on_line, show_path), weak);
            (Some(tint(PURPLE)), Sense::click())
        }
        Row::Comment(ti, ci) => {
            let c = &pc.threads[ti].comments[ci];
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            add(&mut job, COMMENT_INDENT, weak);
            add(&mut job, "│ ", PURPLE);
            add(&mut job, &c.author, visuals.strong_text_color());
            add(
                &mut job,
                &format!("  {}", crate::pr_dialog::since(&c.created_at, now)),
                weak,
            );
            (Some(tint(PURPLE)), Sense::click())
        }
        Row::Body(ti, ci, li) => {
            add(&mut job, COMMENT_INDENT, weak);
            add(&mut job, "│ ", PURPLE);
            add(&mut job, &pc.wrapped[ti][ci][li], text_color);
            (Some(tint(PURPLE)), Sense::hover())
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

    let clickable = matches!(row, Row::File(_) | Row::Thread(_) | Row::Comment(..));
    if !clickable {
        return None;
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let response = match row {
        Row::Comment(..) => response.on_hover_text("Open this comment on GitHub"),
        Row::Thread(_) => response.on_hover_text("Show or hide this thread"),
        _ => response,
    };
    if !response.clicked() {
        return None;
    }
    match row {
        Row::File(fi) => Some(Click::ToggleFile(fi)),
        Row::Thread(ti) => Some(Click::ToggleThread(ti)),
        Row::Comment(ti, ci) => Some(Click::OpenUrl(pc.threads[ti].comments[ci].url.clone())),
        _ => None,
    }
}
