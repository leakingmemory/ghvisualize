// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Window for browsing the files of a repository's local clone: a folder
//! tree (or, with a filter, the matching paths) and the selected file with
//! line numbers. Right-clicking a line asks an agent about it.

use std::collections::BTreeMap;
use std::path::Path;

use eframe::egui::{self, Color32, RichText, Sense, TextStyle, text::LayoutJob};

use crate::conversation::ConvKind;
use crate::model::RepoEntry;
use crate::question::FileRef;

const RED: Color32 = Color32::from_rgb(220, 60, 60);
/// Files larger than this are not shown.
const MAX_FILE: u64 = 4 * 1024 * 1024;
/// Paths listed at most while filtering.
const MAX_MATCHES: usize = 1000;

pub enum BrowserAction {
    None,
    /// Load the file list (again).
    Reload,
    /// Ask an agent a question or give it a task about a line.
    AskAgent(ConvKind, FileRef, String),
}

enum FileView {
    Text(Vec<String>),
    Binary(u64),
    TooLarge(u64),
}

/// A folder in the tree: its subfolders and its files (full paths).
#[derive(Default)]
struct Dir {
    dirs: BTreeMap<String, Dir>,
    files: Vec<String>,
}

impl Dir {
    fn build(files: &[String]) -> Dir {
        let mut root = Dir::default();
        for f in files {
            let mut parts: Vec<&str> = f.split('/').collect();
            parts.pop();
            let mut d = &mut root;
            for p in parts {
                d = d.dirs.entry(p.to_string()).or_default();
            }
            d.files.push(f.clone());
        }
        root
    }
}

pub struct RepoBrowser {
    pub repo: RepoEntry,
    pub open: bool,
    pub loading: bool,
    files: Option<Result<Vec<String>, String>>,
    branch: String,
    tree: Dir,
    filter: String,
    selected: Option<String>,
    view: Option<Result<FileView, String>>,
}

impl RepoBrowser {
    pub fn new(repo: RepoEntry) -> Self {
        Self {
            repo,
            open: true,
            loading: false,
            files: None,
            branch: String::new(),
            tree: Dir::default(),
            filter: String::new(),
            selected: None,
            view: None,
        }
    }

    pub fn key(&self) -> String {
        self.repo.key().to_string()
    }

    pub fn set_files(&mut self, result: Result<(Vec<String>, String), String>) {
        self.loading = false;
        match result {
            Ok((files, branch)) => {
                self.tree = Dir::build(&files);
                self.branch = branch;
                // Keep showing the file if it is still there; re-read it.
                if let Some(sel) = self.selected.clone() {
                    if files.contains(&sel) {
                        self.select(sel);
                    } else {
                        self.selected = None;
                        self.view = None;
                    }
                }
                self.files = Some(Ok(files));
            }
            Err(e) => self.files = Some(Err(e)),
        }
    }

    fn select(&mut self, path: String) {
        self.view = Some(read_file(&Path::new(&self.repo.path).join(&path)));
        self.selected = Some(path);
    }

    pub fn show(&mut self, ctx: &egui::Context) -> BrowserAction {
        let mut action = BrowserAction::None;
        let mut open = self.open;
        egui::Window::new(format!("{} — files", self.repo.display_name()))
            .id(egui::Id::unique(("repo-browser", self.key())))
            .open(&mut open)
            .default_size([1100.0, 650.0])
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&self.repo.path).monospace())
                        .on_hover_text("The local clone's working tree");
                    if !self.branch.is_empty() {
                        ui.label(format!("on {}", self.branch));
                    }
                    if let Some(Ok(f)) = &self.files {
                        ui.weak(format!("{} files", f.len()));
                    }
                    if ui
                        .add_enabled(!self.loading, egui::Button::new("⟳ Refresh"))
                        .clicked()
                    {
                        action = BrowserAction::Reload;
                    }
                    if self.loading {
                        ui.spinner();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.hyperlink_to("Open on GitHub", self.repo.web_url(""));
                    });
                });
                ui.separator();
                match &self.files {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Listing files…");
                        });
                    }
                    Some(Err(e)) => {
                        ui.colored_label(RED, format!("Could not list the files: {e}"));
                    }
                    Some(Ok(_)) => {
                        egui::Panel::left(egui::Id::unique(("repo-browser-tree", self.key())))
                            .resizable(true)
                            .default_size(300.0)
                            .show(ui, |ui| self.file_tree(ui));
                        if let Some(a) = self.file_view(ui) {
                            action = a;
                        }
                    }
                }
            });
        self.open = open;
        action
    }

    fn file_tree(&mut self, ui: &mut egui::Ui) {
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .hint_text("Filter paths")
                .desired_width(f32::INFINITY),
        );
        let mut pick = None;
        egui::ScrollArea::both()
            .id_salt("repo-files")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let filter = self.filter.trim().to_lowercase();
                if filter.is_empty() {
                    tree_ui(ui, &self.tree, "", self.selected.as_deref(), &mut pick);
                    return;
                }
                let Some(Ok(files)) = &self.files else { return };
                let mut shown = 0;
                for f in files.iter().filter(|f| f.to_lowercase().contains(&filter)) {
                    if shown == MAX_MATCHES {
                        ui.weak("… more; narrow the filter");
                        break;
                    }
                    shown += 1;
                    let sel = self.selected.as_deref() == Some(f.as_str());
                    if ui
                        .selectable_label(sel, RichText::new(f).monospace())
                        .clicked()
                    {
                        pick = Some(f.clone());
                    }
                }
                if shown == 0 {
                    ui.weak("No matching files.");
                }
            });
        if let Some(p) = pick {
            self.select(p);
        }
    }

    fn file_view(&mut self, ui: &mut egui::Ui) -> Option<BrowserAction> {
        let Some(path) = self.selected.clone() else {
            ui.centered_and_justified(|ui| {
                ui.weak("Choose a file on the left.");
            });
            return None;
        };
        ui.label(RichText::new(&path).monospace().strong());
        match &self.view {
            None => None,
            Some(Err(e)) => {
                ui.colored_label(RED, e);
                None
            }
            Some(Ok(FileView::Binary(size))) => {
                ui.weak(format!("Binary file ({size} bytes); not shown."));
                None
            }
            Some(Ok(FileView::TooLarge(size))) => {
                ui.weak(format!(
                    "{size} bytes: too large to show (limit {MAX_FILE} bytes)."
                ));
                None
            }
            Some(Ok(FileView::Text(lines))) => {
                let lines = lines.clone();
                self.text_rows(ui, &path, &lines)
            }
        }
    }

    fn text_rows(&self, ui: &mut egui::Ui, path: &str, lines: &[String]) -> Option<BrowserAction> {
        let font = TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.fonts_mut(|f| f.row_height(&font)) + 2.0;
        let weak = ui.visuals().weak_text_color();
        let text = ui.visuals().text_color();
        let mut ask = None;
        egui::ScrollArea::both()
            .id_salt(("repo-file", path))
            .auto_shrink([false, false])
            .show_rows(ui, row_h, lines.len(), |ui, range| {
                for i in range {
                    let mut job = LayoutJob::default();
                    job.append(
                        &format!("{:>6}  ", i + 1),
                        0.0,
                        egui::TextFormat::simple(font.clone(), weak),
                    );
                    job.append(
                        &lines[i].replace('\t', "    "),
                        0.0,
                        egui::TextFormat::simple(font.clone(), text),
                    );
                    let galley = ui.painter().layout_job(job);
                    let width = (galley.size().x + 8.0).max(ui.available_width());
                    let (rect, response) =
                        ui.allocate_exact_size(egui::vec2(width, row_h), Sense::click());
                    if response.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            0.0,
                            ui.visuals().widgets.hovered.weak_bg_fill,
                        );
                    }
                    let pos =
                        egui::pos2(rect.left() + 4.0, rect.center().y - galley.size().y / 2.0);
                    ui.painter().galley(pos, galley, text);
                    response.context_menu(|ui| {
                        if ui.button("Ask an agent about this line…").clicked() {
                            ask = Some((ConvKind::Question, i));
                            ui.close();
                        }
                        if ui.button("Give an agent a task about this line…").clicked() {
                            ask = Some((ConvKind::Task, i));
                            ui.close();
                        }
                    });
                }
            });
        let (kind, i) = ask?;
        let n = i as u32 + 1;
        let where_ = if self.branch.is_empty() || self.branch == "HEAD" {
            "in the working tree".to_string()
        } else {
            format!("in the working tree on `{}`", self.branch)
        };
        let message = format!("About `{path}:{n}` {where_}:\n\n```\n{}\n```\n\n", lines[i]);
        Some(BrowserAction::AskAgent(
            kind,
            FileRef {
                path: path.to_string(),
                start_line: None,
                line: Some(n),
            },
            message,
        ))
    }
}

/// One folder level: subfolders (collapsible) first, then files.
fn tree_ui(
    ui: &mut egui::Ui,
    dir: &Dir,
    prefix: &str,
    selected: Option<&str>,
    pick: &mut Option<String>,
) {
    for (name, sub) in &dir.dirs {
        let full = format!("{prefix}{name}/");
        egui::CollapsingHeader::new(format!("📁 {name}"))
            .id_salt(&full)
            .show(ui, |ui| tree_ui(ui, sub, &full, selected, pick));
    }
    for f in &dir.files {
        let name = f.rsplit('/').next().unwrap_or(f);
        if ui
            .selectable_label(
                selected == Some(f.as_str()),
                RichText::new(name).monospace(),
            )
            .on_hover_text(f)
            .clicked()
        {
            *pick = Some(f.clone());
        }
    }
}

fn read_file(path: &Path) -> Result<FileView, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_FILE {
        return Ok(FileView::TooLarge(meta.len()));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Ok(FileView::Binary(meta.len()));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok(FileView::Text(text.lines().map(String::from).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_tree() {
        let files: Vec<String> = ["README.md", "src/a.rs", "src/bin/x.rs", "src/b.rs"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let t = Dir::build(&files);
        assert_eq!(t.files, vec!["README.md"]);
        let src = &t.dirs["src"];
        assert_eq!(src.files, vec!["src/a.rs", "src/b.rs"]);
        assert_eq!(src.dirs["bin"].files, vec!["src/bin/x.rs"]);
    }
}
