// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Color32, Key, KeyboardShortcut, Modifiers, RichText};
use egui_extras::{Column, TableBuilder};

use crate::about::About;
use crate::agents_ui::AgentsView;
use crate::backend;
use crate::config::{Config, config_path};
use crate::conversation::ConvKind;
use crate::diff_window::{DiffAction, DiffWindow, diff_key};
use crate::instance_key;
use crate::limits_ui::ClaudeLimitsView;
use crate::model::*;
use crate::pairing_ui::{PairingWindow, PhoneSync};
use crate::pr_dialog::{AuthorFilter, DialogAction, PrDialog};
use crate::repo_browser::{BrowserAction, RepoBrowser};
use crate::repo_status::{self, Snapshot};
use crate::tasks::{TaskAction, TaskList};

enum Msg {
    Status(String, RepoStatus),
    /// Result of resolving one picked/dropped directory.
    Added(Result<RepoEntry, String>),
    /// The folder picker closed (with or without a selection).
    PickerClosed,
    /// Open pull requests fetched for the dialog of the repo with this key.
    PullRequests(String, Result<crate::model::PullRequestList, String>),
    /// Pull requests loaded so far while more pages are coming.
    PullRequestsPartial(String, crate::model::PullRequestList),
    /// A merge operation finished for the repo with this key.
    MergeOpDone(String, Result<String, String>),
    /// Parsed diff for the diff window with this key (see `diff_key`).
    /// The note says where the diff came from when not from GitHub.
    PullRequestDiff(String, Result<(crate::diff::Diff, Option<String>), String>),
    /// Review comment threads for the diff window with this key.
    ReviewThreads(String, Result<Vec<crate::model::ReviewThread>, String>),
    /// A review was posted from the diff window with this key (its URL), with
    /// the ids of the draft items it posted.
    ReviewSubmitted(String, Result<String, String>, Vec<String>, &'static str),
    /// Submitted reviews for the diff window with this key.
    Reviews(String, Result<Vec<crate::model::Review>, String>),
    /// A thread, comment or review action finished in that diff window.
    ThreadOpDone(String, Result<String, String>),
    /// The files and branch of the clone of the repository with this key.
    RepoFiles(String, Result<(Vec<String>, String), String>),
    /// A review task's pull request was fetched; open its diff window (and
    /// the submit dialog when the flag is set).
    TaskPullRequest(RepoEntry, u64, Result<PullRequest, String>, bool),
    /// GitHub's view of a review task's pull request (draft file, number).
    TaskReviewState(PathBuf, u64, Result<backend::ReviewState, String>),
}

const ADD_SHORTCUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const REFRESH_SHORTCUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F5);
const QUIT_SHORTCUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Q);

pub struct App {
    config: Config,
    statuses: HashMap<String, RepoStatus>,
    in_flight: HashSet<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    picker_open: bool,
    /// Directories currently being resolved into repo entries.
    resolving: usize,
    message: Option<(String, bool)>, // (text, is_error)
    /// Agent drafts waiting for a decision.
    tasks: TaskList,
    /// Diff windows being opened for review tasks.
    opening_tasks: HashSet<String>,
    last_refresh: Option<Instant>,
    pending_remove: Option<String>,
    about: About,
    /// Pull request windows, kept after closing so reopening is instant.
    pr_dialogs: Vec<PrDialog>,
    /// Open diff windows; dropped when closed, as diffs can be large.
    diff_windows: Vec<DiffWindow>,
    /// File browsers of local clones.
    repo_browsers: Vec<RepoBrowser>,
    /// Agents serving the inbox.
    agents: AgentsView,
    pairing: PairingWindow,
    /// Keeps the paired phones up to date, in the background.
    phone_sync: PhoneSync,
    /// Claude Code's plan usage, in the menu bar.
    claude: ClaudeLimitsView,
    /// The digest of the repository status last saved for the phones.
    repo_status_digest: Option<String>,
}

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const ORANGE: Color32 = Color32::from_rgb(230, 140, 40);
const YELLOW: Color32 = Color32::from_rgb(200, 180, 40);
const GREEN: Color32 = Color32::from_rgb(60, 170, 80);

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = channel();
        let mut app = Self {
            config: Config::load(),
            statuses: HashMap::new(),
            in_flight: HashSet::new(),
            tx,
            rx,
            picker_open: false,
            resolving: 0,
            message: None,
            tasks: TaskList::new(),
            opening_tasks: HashSet::new(),
            last_refresh: None,
            pending_remove: None,
            about: About::default(),
            pr_dialogs: Vec::new(),
            diff_windows: Vec::new(),
            repo_browsers: Vec::new(),
            agents: AgentsView::default(),
            pairing: PairingWindow::default(),
            phone_sync: PhoneSync::start(&cc.egui_ctx),
            claude: ClaudeLimitsView::default(),
            repo_status_digest: None,
        };
        app.tasks.list_height = app.config.task_list_height;
        // This installation's identity, created on first start.
        app.about.instance_key = Some(
            instance_key::InstanceKey::load_or_create()
                .map(|k| k.public().fingerprint())
                .map_err(|e| format!("{e:#}")),
        );
        app.refresh_all(&cc.egui_ctx);
        app
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save() {
            self.message = Some((format!("Failed to save config: {e}"), true));
        }
    }

    fn refresh(&mut self, repo: &RepoEntry, ctx: &egui::Context) {
        let key = repo.key().to_string();
        if !self.in_flight.insert(key.clone()) {
            return;
        }
        let tx = self.tx.clone();
        let repo = repo.clone();
        let git_fetch = self.config.git_fetch;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // The pull requests and commits for the phones, if there are any.
            let details = crate::phone_sync::has_peers();
            let status = backend::fetch_status(&repo, git_fetch, details);
            let _ = tx.send(Msg::Status(key, status));
            ctx.request_repaint();
        });
    }

    /// Save the repository status for the paired phones (see
    /// `repo_status.rs`); the phone sync sends it. Syncs at once when the
    /// content changed.
    fn save_repo_status(&mut self) {
        if !crate::phone_sync::has_peers() {
            return;
        }
        let Some(dir) = instance_key::key_dir() else {
            return;
        };
        let snapshot = Snapshot::new(
            self.config
                .repos
                .iter()
                .map(|r| (r, self.statuses.get(r.key()))),
            crate::sealed::now(),
        );
        if let Err(e) = repo_status::save(&repo_status::path_in(&dir), &snapshot) {
            self.message = Some((
                format!("Could not save the repository status for the phones: {e:#}"),
                true,
            ));
            return;
        }
        let digest = snapshot.digest();
        if self.repo_status_digest.as_ref() != Some(&digest) {
            self.repo_status_digest = Some(digest);
            self.phone_sync.sync_now();
        }
    }

    fn refresh_all(&mut self, ctx: &egui::Context) {
        self.last_refresh = Some(Instant::now());
        for repo in self.config.repos.clone() {
            self.refresh(&repo, ctx);
        }
    }

    /// Open a native folder picker (in a worker thread so the UI keeps running).
    fn open_picker(&mut self, ctx: &egui::Context) {
        if self.picker_open {
            return;
        }
        self.picker_open = true;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let dirs = rfd::FileDialog::new()
                .set_title("Add local repository clone(s)")
                .pick_folders()
                .unwrap_or_default();
            let _ = tx.send(Msg::PickerClosed);
            resolve_dirs(dirs, &tx);
            ctx.request_repaint();
        });
    }

    fn add_dirs(&mut self, dirs: Vec<PathBuf>, ctx: &egui::Context) {
        if dirs.is_empty() {
            return;
        }
        self.resolving += dirs.len();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            resolve_dirs(dirs, &tx);
            ctx.request_repaint();
        });
    }

    fn handle_messages(&mut self, ctx: &egui::Context) {
        let mut refreshed = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Status(key, status) => {
                    self.in_flight.remove(&key);
                    refreshed = true;
                    let Some(idx) = self.config.repos.iter().position(|r| r.key() == key) else {
                        continue; // removed meanwhile
                    };
                    if let Some(new) = status
                        .resolved
                        .as_ref()
                        .filter(|n| **n != self.config.repos[idx])
                    {
                        // Remote changed in the clone; key stays the same since it is the path.
                        if new.path == key {
                            self.config.repos[idx] = new.clone();
                            self.save();
                        }
                    }
                    self.statuses.insert(key, status);
                }
                Msg::PickerClosed => self.picker_open = false,
                Msg::ReviewThreads(key, result) => {
                    if let Some(w) = self.diff_windows.iter_mut().find(|w| w.key() == key) {
                        w.set_threads(result);
                    }
                }
                Msg::ReviewSubmitted(key, result, ids, event) => {
                    let ok = result.is_ok();
                    if let Some(idx) = self.diff_windows.iter().position(|w| w.key() == key) {
                        self.diff_windows[idx].submitted(result, &ids, event);
                        if ok {
                            // Show the posted comments as GitHub threads.
                            self.fetch_threads(idx, ctx);
                        }
                    }
                }
                Msg::RepoFiles(key, result) => {
                    if let Some(b) = self.repo_browsers.iter_mut().find(|b| b.key() == key) {
                        b.set_files(result);
                    }
                }
                Msg::Reviews(key, result) => {
                    if let Some(w) = self.diff_windows.iter_mut().find(|w| w.key() == key) {
                        w.set_reviews(result);
                    }
                }
                Msg::ThreadOpDone(key, result) => {
                    let ok = result.is_ok();
                    if let Some(idx) = self.diff_windows.iter().position(|w| w.key() == key) {
                        self.diff_windows[idx].thread_op_done(result);
                        if ok {
                            self.fetch_threads(idx, ctx);
                        }
                    }
                }
                Msg::TaskPullRequest(repo, number, result, submit) => {
                    self.opening_tasks.remove(&diff_key(&repo, number));
                    match result {
                        Ok(pr) => {
                            if self
                                .message
                                .as_ref()
                                .is_some_and(|(m, _)| m.starts_with("Opening #"))
                            {
                                self.message = None;
                            }
                            self.open_diff(repo.clone(), pr, None, ctx);
                            if submit {
                                let key = diff_key(&repo, number);
                                if let Some(w) =
                                    self.diff_windows.iter_mut().find(|w| w.key() == key)
                                {
                                    w.open_submit_form();
                                }
                            }
                        }
                        Err(e) => self.message = Some((e, true)),
                    }
                }
                Msg::TaskReviewState(path, number, result) => {
                    // Failures are retried at the next check.
                    let Ok(state) = result else { continue };
                    let settled = crate::agent::load(&path).and_then(|d| {
                        let Some(mut d) = d else { return Ok(None) };
                        if !d.settle_from_github(&state.state, &state.viewer_reviews) {
                            return Ok(None);
                        }
                        let action = d.outcome.as_ref().map(|o| o.action.clone());
                        crate::agent::save(&path, &mut d).map(|()| action)
                    });
                    match settled {
                        Ok(Some(action)) => {
                            self.message =
                                Some((format!("Review task #{number} closed: {action}."), false));
                            self.tasks.rescan();
                        }
                        Ok(None) => {}
                        Err(e) => self.message = Some((format!("{e:#}"), true)),
                    }
                }
                Msg::PullRequestDiff(key, result) => {
                    if let Some(w) = self.diff_windows.iter_mut().find(|w| w.key() == key) {
                        w.set_result(result);
                    }
                }
                Msg::MergeOpDone(key, result) => {
                    let ok = result.is_ok();
                    if let Some(idx) = self.pr_dialogs.iter().position(|d| d.repo.key() == key) {
                        self.pr_dialogs[idx].op_finished(result);
                        if ok {
                            // Show the new state: the PR list and the repo's counts.
                            self.fetch_pull_requests(idx, ctx);
                            let repo = self.pr_dialogs[idx].repo.clone();
                            self.refresh(&repo, ctx);
                        }
                    }
                }
                Msg::PullRequestsPartial(key, prs) => {
                    if let Some(d) = self.pr_dialogs.iter_mut().find(|d| d.repo.key() == key) {
                        d.set_partial(prs);
                    }
                }
                Msg::PullRequests(key, result) => {
                    if let Some(d) = self.pr_dialogs.iter_mut().find(|d| d.repo.key() == key) {
                        d.set_result(result);
                    }
                }
                Msg::Added(result) => {
                    self.resolving = self.resolving.saturating_sub(1);
                    match result {
                        Ok(entry) => self.add_entry(entry, ctx),
                        Err(e) => self.message = Some((e, true)),
                    }
                }
            }
        }
        // Once a refresh has come in for every repository.
        if refreshed && self.in_flight.is_empty() {
            self.save_repo_status();
        }
    }

    fn add_entry(&mut self, entry: RepoEntry, ctx: &egui::Context) {
        if self.config.repos.iter().any(|r| r.key() == entry.key()) {
            self.message = Some((format!("{} is already monitored", entry.path), true));
            return;
        }
        let mut msg = format!("Added {} ({})", entry.display_name(), entry.path);
        if let Some(other) = self.config.repos.iter().find(|r| r.same_remote(&entry)) {
            msg.push_str(&format!(" — note: same remote as {}", other.path));
        }
        self.message = Some((msg, false));
        self.config.repos.push(entry.clone());
        self.save();
        self.refresh(&entry, ctx);
    }

    /// Show the pull request window of a repo, (re)loading its list.
    fn open_pull_requests(&mut self, repo: &RepoEntry, authors: AuthorFilter, ctx: &egui::Context) {
        let idx = match self
            .pr_dialogs
            .iter()
            .position(|d| d.repo.key() == repo.key())
        {
            Some(i) => {
                // The remote may have changed since the window was created.
                self.pr_dialogs[i].repo = repo.clone();
                self.pr_dialogs[i].open = true;
                i
            }
            None => {
                self.pr_dialogs.push(PrDialog::new(repo.clone()));
                self.pr_dialogs.len() - 1
            }
        };
        self.pr_dialogs[idx].authors = authors;
        self.fetch_pull_requests(idx, ctx);
    }

    fn fetch_pull_requests(&mut self, idx: usize, ctx: &egui::Context) {
        let dialog = &mut self.pr_dialogs[idx];
        if dialog.loading {
            return;
        }
        dialog.loading = true;
        let repo = dialog.repo.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let key = repo.key().to_string();
            let result = backend::fetch_pull_requests_paged(&repo, |sofar| {
                let _ = tx.send(Msg::PullRequestsPartial(key.clone(), sofar.clone()));
                ctx.request_repaint();
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::PullRequests(key, result));
            ctx.request_repaint();
        });
    }

    fn show_pr_dialogs(&mut self, ctx: &egui::Context) {
        for idx in 0..self.pr_dialogs.len() {
            if !self.pr_dialogs[idx].open {
                continue;
            }
            match self.pr_dialogs[idx].show(ctx) {
                DialogAction::None => {}
                DialogAction::Refresh => self.fetch_pull_requests(idx, ctx),
                DialogAction::RunOp(op) => {
                    let repo = self.pr_dialogs[idx].repo.clone();
                    let tx = self.tx.clone();
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let result =
                            backend::run_merge_op(&repo, &op).map_err(|e| format!("{e:#}"));
                        let _ = tx.send(Msg::MergeOpDone(repo.key().to_string(), result));
                        ctx.request_repaint();
                    });
                }
                DialogAction::OpenDiff(pr, stack) => {
                    let repo = self.pr_dialogs[idx].repo.clone();
                    self.open_diff(repo, pr, stack, ctx);
                }
            }
        }
        for idx in 0..self.diff_windows.len() {
            match self.diff_windows[idx].show(ctx) {
                DiffAction::None => {}
                DiffAction::Refresh => self.fetch_diff(idx, ctx),
                DiffAction::AskAgent(kind, r, message) => {
                    let w = &self.diff_windows[idx];
                    let (repo, pr) = (w.repo.clone(), w.pr.number);
                    self.tasks.conversations.start_with(
                        kind,
                        Some(repo),
                        Some(pr),
                        r.into_iter().collect(),
                        message,
                    );
                }
                DiffAction::ThreadOp(op) => {
                    let w = &self.diff_windows[idx];
                    let (repo, key) = (w.repo.clone(), w.key());
                    let tx = self.tx.clone();
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let result =
                            backend::run_thread_op(&repo, &op).map_err(|e| format!("{e:#}"));
                        let _ = tx.send(Msg::ThreadOpDone(key, result));
                        ctx.request_repaint();
                    });
                }
                DiffAction::Submit(review, ids) => {
                    let w = &self.diff_windows[idx];
                    let (repo, key) = (w.repo.clone(), w.key());
                    let tx = self.tx.clone();
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let result =
                            backend::submit_review(&repo, &review).map_err(|e| format!("{e:#}"));
                        let _ = tx.send(Msg::ReviewSubmitted(key, result, ids, review.event));
                        ctx.request_repaint();
                    });
                }
            }
        }
        self.diff_windows.retain(|w| w.open);
        for idx in 0..self.repo_browsers.len() {
            match self.repo_browsers[idx].show(ctx) {
                BrowserAction::None => {}
                BrowserAction::Reload => self.load_files(idx, ctx),
                BrowserAction::AskAgent(kind, r, message) => {
                    let repo = self.repo_browsers[idx].repo.clone();
                    self.tasks
                        .conversations
                        .start_with(kind, Some(repo), None, vec![r], message);
                }
            }
        }
        self.repo_browsers.retain(|b| b.open);
    }

    /// Open a review task: its pull request's diff window, fetching the pull
    /// request first when the window is not open yet.
    fn open_pr(&mut self, repo: RepoEntry, number: u64, submit: bool, ctx: &egui::Context) {
        let key = diff_key(&repo, number);
        if let Some(w) = self.diff_windows.iter_mut().find(|w| w.key() == key) {
            w.open = true;
            ctx.move_to_top(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique(("pr-diff", key)),
            ));
            if submit {
                w.open_submit_form();
            }
            return;
        }
        if !self.opening_tasks.insert(key) {
            return;
        }
        self.message = Some((format!("Opening #{number}…"), false));
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = backend::fetch_pull_request(&repo, number)
                .map(|(pr, _)| pr)
                .map_err(|e| format!("Could not open #{number}: {e:#}"));
            let _ = tx.send(Msg::TaskPullRequest(repo, number, result, submit));
            ctx.request_repaint();
        });
    }

    /// Show the diff window of a pull request, loading the diff if it is new.
    fn open_diff(
        &mut self,
        repo: RepoEntry,
        pr: PullRequest,
        stack: Option<crate::stack::StackContext>,
        ctx: &egui::Context,
    ) {
        let key = diff_key(&repo, pr.number);
        if let Some(w) = self.diff_windows.iter_mut().find(|w| w.key() == key) {
            // Already open: bring it to the front.
            ctx.move_to_top(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique(("pr-diff", key)),
            ));
            w.pr = pr;
            if stack.is_none() {
                w.whole_stack = false;
            }
            w.stack = stack;
            return;
        }
        self.diff_windows.push(DiffWindow::new(repo, pr, stack));
        self.fetch_diff(self.diff_windows.len() - 1, ctx);
    }

    fn fetch_diff(&mut self, idx: usize, ctx: &egui::Context) {
        let w = &mut self.diff_windows[idx];
        if w.loading {
            return;
        }
        w.loading = true;
        let (repo, pr, key) = (w.repo.clone(), w.pr.clone(), w.key());
        let whole_stack = w.stack.clone().filter(|_| w.whole_stack);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = match &whole_stack {
                Some(s) => backend::stack_diff(&repo, &pr, &s.root_base_ref, &s.root_base_oid),
                None => backend::pull_request_diff(&repo, &pr),
            };
            let result = result
                .map(|(text, note)| (crate::diff::parse(&text), note))
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::PullRequestDiff(key.clone(), result));
            ctx.request_repaint();
            // Comments come after the diff, so the diff shows up first.
            let threads =
                backend::fetch_review_threads(&repo, pr.number).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::ReviewThreads(key.clone(), threads));
            ctx.request_repaint();
            let reviews = backend::fetch_reviews(&repo, pr.number).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Reviews(key, reviews));
            ctx.request_repaint();
        });
    }

    /// Reload the review threads and reviews of a diff window.
    fn fetch_threads(&mut self, idx: usize, ctx: &egui::Context) {
        let w = &self.diff_windows[idx];
        let (repo, number, key) = (w.repo.clone(), w.pr.number, w.key());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let threads =
                backend::fetch_review_threads(&repo, number).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::ReviewThreads(key.clone(), threads));
            ctx.request_repaint();
            let reviews = backend::fetch_reviews(&repo, number).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Reviews(key, reviews));
            ctx.request_repaint();
        });
    }

    /// Show the file browser of a repository's clone, opening it if needed.
    fn browse(&mut self, repo: &RepoEntry, ctx: &egui::Context) {
        if let Some(b) = self
            .repo_browsers
            .iter_mut()
            .find(|b| b.key() == repo.key())
        {
            b.open = true;
            ctx.move_to_top(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique(("repo-browser", repo.key().to_string())),
            ));
            return;
        }
        self.repo_browsers.push(RepoBrowser::new(repo.clone()));
        self.load_files(self.repo_browsers.len() - 1, ctx);
    }

    fn load_files(&mut self, idx: usize, ctx: &egui::Context) {
        let b = &mut self.repo_browsers[idx];
        if b.loading {
            return;
        }
        b.loading = true;
        let (path, key) = (b.repo.path.clone(), b.key());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = backend::list_files(&path).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::RepoFiles(key, result));
            ctx.request_repaint();
        });
    }

    fn remove(&mut self, key: &str) {
        self.config.repos.retain(|r| r.key() != key);
        self.pr_dialogs.retain(|d| d.repo.key() != key);
        self.diff_windows.retain(|w| w.repo.key() != key);
        self.repo_browsers.retain(|b| b.repo.key() != key);
        self.statuses.remove(key);
        self.save();
        self.save_repo_status();
    }

    fn handle_input(&mut self, ctx: &egui::Context) {
        let (add, refresh, quit, dropped) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&ADD_SHORTCUT),
                i.consume_shortcut(&REFRESH_SHORTCUT),
                i.consume_shortcut(&QUIT_SHORTCUT),
                std::mem::take(&mut i.raw.dropped_files),
            )
        });
        if add {
            self.open_picker(ctx);
        }
        if refresh {
            self.refresh_all(ctx);
        }
        if quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let dirs: Vec<PathBuf> = dropped
            .iter()
            .map(|f| f.path().to_path_buf())
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        self.add_dirs(dirs, ctx);
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                let add = egui::Button::new("Add repository…")
                    .shortcut_text(ctx.format_shortcut(&ADD_SHORTCUT));
                if ui.add_enabled(!self.picker_open, add).clicked() {
                    self.open_picker(&ctx);
                }
                let refresh = egui::Button::new("Refresh all")
                    .shortcut_text(ctx.format_shortcut(&REFRESH_SHORTCUT));
                if ui.add(refresh).clicked() {
                    self.refresh_all(&ctx);
                }
                ui.separator();
                let quit =
                    egui::Button::new("Quit").shortcut_text(ctx.format_shortcut(&QUIT_SHORTCUT));
                if ui.add(quit).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Agent", |ui| {
                if ui
                    .button("Ask an agent…")
                    .on_hover_text(
                        "Send a question or request to an agent serving ghvisualize \
                         (ghvisualize-agent inbox); its reply becomes a task",
                    )
                    .clicked()
                {
                    self.tasks.conversations.start();
                    ui.close();
                }
            });
            ui.menu_button("Settings", |ui| {
                let mut changed = false;
                ui.horizontal(|ui| {
                    ui.label("Auto refresh every");
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.config.refresh_minutes)
                                .range(0..=1440)
                                .suffix(" min"),
                        )
                        .on_hover_text("0 disables automatic refresh")
                        .changed();
                });
                changed |= ui
                    .checkbox(&mut self.config.git_fetch, "Run git fetch on refresh")
                    .on_hover_text(
                        "Updates ahead/behind counts; contacts the remote for every clone",
                    )
                    .changed();
                if changed {
                    self.save();
                }
                ui.separator();
                if ui
                    .button("Phone pairing…")
                    .on_hover_text("Pair a phone through an S3-compatible bucket")
                    .clicked()
                {
                    self.pairing.open = true;
                    ui.close();
                }
                ui.separator();
                if ui
                    .checkbox(
                        &mut self.config.show_claude_limits,
                        "Show Claude Code plan usage",
                    )
                    .on_hover_text(
                        "5-hour and weekly limits in the menu bar, from Claude Code's \
                         status line (ghvisualize-agent statusline)",
                    )
                    .changed()
                {
                    self.save();
                }
                if ui
                    .button("Claude Code usage…")
                    .on_hover_text("The usage in detail, and how to connect Claude Code")
                    .clicked()
                {
                    self.claude.open = true;
                    ui.close();
                }
                if self.config.show_claude_limits && !self.claude.has_data() {
                    ui.weak("Not connected yet: see Claude Code usage…");
                }
                if let Some(p) = config_path() {
                    ui.separator();
                    ui.weak(format!("Config: {}", p.display()));
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About ghvisualize").clicked() {
                    self.about.open = true;
                }
            });

            // Right side: agents, and the activity indicator.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.agents.indicator(ui);
                ui.separator();
                if self.config.show_claude_limits && self.claude.indicator(ui) {
                    ui.separator();
                }
                if let Some(why) = self.phone_sync.failure() {
                    let text = RichText::new("phone sync failed").color(RED);
                    if ui
                        .link(text)
                        .on_hover_text(format!("{why}\n\nClick for the phone settings."))
                        .clicked()
                    {
                        self.pairing.open = true;
                    }
                    ui.separator();
                }
                let busy = self.in_flight.len() + self.resolving;
                if busy > 0 || self.picker_open {
                    ui.label(format!("{busy} pending"));
                    ui.spinner();
                }
            });
        });
    }

    fn message_bar(&mut self, ui: &mut egui::Ui) {
        if let Some((msg, is_err)) = &self.message {
            let mut dismiss = false;
            ui.horizontal(|ui| {
                ui.colored_label(if *is_err { RED } else { GREEN }, msg);
                dismiss = ui.small_button("✕").clicked();
            });
            if dismiss {
                self.message = None;
            }
        }
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let repos = self.config.repos.clone();
        let mut to_refresh = Vec::new();
        let mut show_prs = None;
        let mut to_remove = None;
        let mut to_browse: Option<RepoEntry> = None;
        let mut to_ask: Option<(ConvKind, RepoEntry)> = None;

        let headers = [
            ("Repository", "Remote repository; hover for the local path"),
            (
                "Local clone",
                "Branch, uncommitted files, ahead/behind upstream",
            ),
            ("Issues", "Open issues (unassigned)"),
            (
                "Pull requests",
                "Open PRs, by who opened them; how many request your review",
            ),
            (
                "Dependabot",
                "Open Dependabot alerts by severity: C critical, H high, M medium, L low",
            ),
            ("Code scanning", "Open code scanning alerts by severity"),
            ("Secrets", "Open secret scanning alerts"),
            ("Updated", ""),
            ("", ""),
        ];

        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(220.0).at_least(120.0).clip(true))
            .column(Column::initial(200.0).clip(true))
            .column(Column::initial(110.0))
            .column(Column::initial(300.0))
            .column(Column::initial(170.0))
            .column(Column::initial(170.0))
            .column(Column::initial(70.0))
            .column(Column::initial(80.0))
            .column(Column::remainder().at_least(90.0))
            .header(24.0, |mut header| {
                for (title, tip) in headers {
                    header.col(|ui| {
                        let r = ui.strong(title);
                        if !tip.is_empty() {
                            r.on_hover_text(tip);
                        }
                    });
                }
            })
            .body(|mut body| {
                for repo in &repos {
                    let key = repo.key().to_string();
                    let status = self.statuses.get(&key);
                    let loading = self.in_flight.contains(&key);
                    body.row(26.0, |mut row| {
                        row.col(|ui| {
                            let name = ui.link(repo.display_name()).on_hover_text(format!(
                                "Browse the files of the local clone\n{}\nRight-click to \
                                 open it on GitHub or ask an agent about it",
                                repo.path
                            ));
                            if name.clicked() {
                                to_browse = Some(repo.clone());
                            }
                            name.context_menu(|ui| {
                                if ui.button("Browse files").clicked() {
                                    to_browse = Some(repo.clone());
                                    ui.close();
                                }
                                if ui.button("Open on GitHub").clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(repo.web_url("")));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("Ask an agent about this repository…").clicked() {
                                    to_ask = Some((ConvKind::Question, repo.clone()));
                                    ui.close();
                                }
                                if ui
                                    .button("Give an agent a task for this repository…")
                                    .clicked()
                                {
                                    to_ask = Some((ConvKind::Task, repo.clone()));
                                    ui.close();
                                }
                            });
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.local), loading, |ui, l| {
                                ui.label(&l.branch).on_hover_text(&repo.path);
                                if l.dirty_files > 0 {
                                    ui.colored_label(ORANGE, format!("✎{}", l.dirty_files))
                                        .on_hover_text("uncommitted/untracked files");
                                }
                                if l.ahead > 0 {
                                    ui.label(format!("↑{}", l.ahead))
                                        .on_hover_text("commits ahead of upstream");
                                }
                                if l.behind > 0 {
                                    ui.colored_label(YELLOW, format!("↓{}", l.behind))
                                        .on_hover_text("commits behind upstream");
                                }
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.issues), loading, |ui, i| {
                                count_link(ui, i.open, &repo.web_url("/issues"), None);
                                if i.unassigned > 0 {
                                    ui.weak(format!("({} unassigned)", i.unassigned));
                                }
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.prs), loading, |ui, p| {
                                if let Some(f) = pr_cell(ui, p, repo) {
                                    show_prs = Some((repo.clone(), f));
                                }
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.dependabot), loading, |ui, c| {
                                severity(ui, c, &repo.web_url("/security/dependabot"))
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.code_scanning), loading, |ui, c| {
                                severity(ui, c, &repo.web_url("/security/code-scanning"))
                            })
                        });
                        row.col(|ui| {
                            section(ui, status.map(|s| &s.secret_scanning), loading, |ui, n| {
                                count_link(
                                    ui,
                                    *n,
                                    &repo.web_url("/security/secret-scanning"),
                                    Some(RED),
                                );
                            })
                        });
                        row.col(|ui| {
                            if loading {
                                ui.spinner();
                            } else if let Some(s) = status {
                                ui.weak(ago(s.fetched_at));
                            }
                        });
                        row.col(|ui| {
                            if ui.small_button("⟳").on_hover_text("Refresh").clicked() {
                                to_refresh.push(repo.clone());
                            }
                            if self.pending_remove.as_deref() == Some(key.as_str()) {
                                if ui
                                    .small_button(RichText::new("Remove?").color(RED))
                                    .clicked()
                                {
                                    to_remove = Some(key.clone());
                                }
                                if ui.small_button("Cancel").clicked() {
                                    self.pending_remove = None;
                                }
                            } else if ui
                                .small_button("🗑")
                                .on_hover_text("Stop monitoring (the clone is not touched)")
                                .clicked()
                            {
                                self.pending_remove = Some(key.clone());
                            }
                        });
                    });
                }
            });

        for r in to_refresh {
            self.refresh(&r, &ctx);
        }
        if let Some(r) = to_browse {
            self.browse(&r, &ctx);
        }
        if let Some((kind, repo)) = to_ask {
            self.tasks
                .conversations
                .start_with(kind, Some(repo), None, Vec::new(), String::new());
        }
        if let Some((r, authors)) = show_prs {
            self.open_pull_requests(&r, authors, &ctx);
        }
        if let Some(k) = to_remove {
            self.pending_remove = None;
            self.remove(&k);
        }
    }
}

fn resolve_dirs(dirs: Vec<PathBuf>, tx: &Sender<Msg>) {
    for dir in dirs {
        let r = backend::resolve_clone(&dir).map_err(|e| format!("{}: {e:#}", dir.display()));
        let _ = tx.send(Msg::Added(r));
    }
}

/// Render a section value, an error marker, or a spinner while loading.
fn section<T>(
    ui: &mut egui::Ui,
    v: Option<&Section<T>>,
    loading: bool,
    f: impl FnOnce(&mut egui::Ui, &T),
) {
    match v {
        None if loading => {
            ui.spinner();
        }
        None => {
            ui.weak("—");
        }
        Some(Ok(t)) => f(ui, t),
        Some(Err(e)) => {
            ui.weak("n/a").on_hover_text(e);
        }
    }
}

/// The pull request cell: the total, then other people's, the user's own
/// and bots' pull requests, and how many request the user's review. Returns
/// the author filter to open the pull request window with, if clicked.
fn pr_cell(ui: &mut egui::Ui, p: &PrSummary, repo: &RepoEntry) -> Option<AuthorFilter> {
    let mut clicked = None;
    let partial = if p.complete {
        ""
    } else {
        "\n(some pages failed to load; counts are partial)"
    };
    let states = format!(
        "{} draft · {} approved · {} changes requested · {} awaiting review{partial}",
        p.draft, p.approved, p.changes_requested, p.review_required
    );
    if count_label(
        ui,
        p.open,
        &format!("Show all open pull requests\n{states}"),
        None,
    )
    .clicked()
    {
        clicked = Some(AuthorFilter::All);
    }
    if p.open == 0 {
        return clicked;
    }
    ui.weak("·");
    let mut others = RichText::new(format!("{} others", p.others));
    if p.others > 0 {
        others = others.strong();
    }
    let tip = format!(
        "Other people's pull requests ({} awaiting review)",
        p.others_review_required
    );
    if ui.link(others).on_hover_text(tip).clicked() {
        clicked = Some(AuthorFilter::Others);
    }
    if p.mine > 0
        && ui
            .link(RichText::new(format!("{} mine", p.mine)).weak())
            .on_hover_text("Your own pull requests")
            .clicked()
    {
        clicked = Some(AuthorFilter::Mine);
    }
    if p.bots > 0
        && ui
            .link(RichText::new(format!("{} bots", p.bots)).weak())
            .on_hover_text("Pull requests opened by bots (Dependabot, Renovate, …)")
            .clicked()
    {
        clicked = Some(AuthorFilter::Bots);
    }
    if p.for_viewer > 0 {
        let url = repo.web_url("/pulls?q=is%3Apr+is%3Aopen+review-requested%3A%40me");
        if ui
            .link(
                RichText::new(format!("{} for you", p.for_viewer))
                    .strong()
                    .color(ORANGE),
            )
            .on_hover_text(format!(
                "Pull requests that request your review, directly or through a team\n{url}"
            ))
            .clicked()
        {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
    clicked
}

/// A clickable count: green when zero, `nonzero_color` (if any) otherwise.
fn count_label(
    ui: &mut egui::Ui,
    n: u32,
    hover: &str,
    nonzero_color: Option<Color32>,
) -> egui::Response {
    let mut text = RichText::new(n.to_string()).strong();
    if n == 0 {
        text = text.color(GREEN);
    } else if let Some(c) = nonzero_color {
        text = text.color(c);
    }
    ui.link(text).on_hover_text(hover)
}

/// A count that opens `url` in the browser when clicked.
fn count_link(ui: &mut egui::Ui, n: u32, url: &str, nonzero_color: Option<Color32>) {
    if count_label(ui, n, url, nonzero_color).clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
}

fn severity(ui: &mut egui::Ui, c: &SeverityCounts, url: &str) {
    if c.total() == 0 {
        count_link(ui, 0, url, None);
        return;
    }
    let mut parts: Vec<(String, Color32)> = Vec::new();
    for (label, n, color) in [
        ("C", c.critical, RED),
        ("H", c.high, ORANGE),
        ("M", c.medium, YELLOW),
        ("L", c.low, ui.visuals().text_color()),
        ("?", c.unknown, ui.visuals().weak_text_color()),
    ] {
        if n > 0 {
            parts.push((format!("{n}{label}"), color));
        }
    }
    let worst = parts.first().map(|p| p.1).unwrap_or(GREEN);
    count_link(ui, c.total(), url, Some(worst));
    for (t, color) in parts {
        ui.label(RichText::new(t).color(color).small());
    }
}

fn ago(t: SystemTime) -> String {
    let s = t.elapsed().unwrap_or_default().as_secs();
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", s / 60),
        _ => format!("{}h ago", s / 3600),
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.handle_messages(ctx);
        self.handle_input(ctx);
        if self.phone_sync.drain() {
            // A phone answered or replied: show it at once.
            self.tasks.rescan();
        }

        if self.config.refresh_minutes > 0 {
            let interval = Duration::from_secs(self.config.refresh_minutes as u64 * 60);
            match self.last_refresh {
                Some(t) if t.elapsed() < interval => {
                    ctx.request_repaint_after(interval - t.elapsed());
                }
                _ => self.refresh_all(ctx),
            }
        }
        // Keep the "updated x ago" column fresh.
        ctx.request_repaint_after(Duration::from_secs(30));

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        self.tasks.scan_if_due(&self.config.repos, ctx);
        self.agents.scan_if_due();
        if self.config.show_claude_limits || self.claude.open {
            self.claude.scan_if_due(ctx);
        }
        self.agents.window(ctx, &self.tasks.conversations.open);
        for task in self.tasks.due_checks() {
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let result = backend::fetch_review_state(&task.repo, task.number)
                    .map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::TaskReviewState(task.path, task.number, result));
                ctx.request_repaint();
            });
        }
        if self.tasks.take_attention() {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
        if let Some(TaskAction::OpenPr(repo, n)) = self.tasks.dialog(ctx, &self.config.repos) {
            self.open_pr(repo, n, false, ctx);
        }
        if !self.tasks.is_empty() {
            let action = self.tasks.panel(ui, &self.config.repos);
            if self.tasks.take_resized() {
                self.config.task_list_height = self.tasks.list_height;
                self.save();
            }
            match action {
                Some(TaskAction::Review(t)) => self.open_pr(t.repo, t.number, false, ctx),
                Some(TaskAction::Submit(t)) => self.open_pr(t.repo, t.number, true, ctx),
                Some(TaskAction::OpenPr(repo, n)) => self.open_pr(repo, n, false, ctx),
                None => {}
            }
        }
        if self.message.is_some() {
            egui::Panel::bottom("message").show(ui, |ui| self.message_bar(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| {
            if self.config.repos.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() / 3.0);
                    ui.weak("No repositories monitored yet.");
                    ui.add_space(8.0);
                    if ui
                        .add_enabled(!self.picker_open, egui::Button::new("Add repository…"))
                        .clicked()
                    {
                        self.open_picker(ctx);
                    }
                    ui.add_space(4.0);
                    ui.weak("…or drop local clone folders onto this window.");
                });
            } else {
                egui::ScrollArea::horizontal().show(ui, |ui| self.table(ui));
            }
        });

        self.about.show(ctx);
        self.claude.window(ctx);
        self.pairing.show(ctx, &mut self.phone_sync);
        self.show_pr_dialogs(ctx);

        // Highlight the window while folders are being dragged over it.
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("drop"),
            ));
            let rect = ctx.content_rect();
            painter.rect_filled(rect, 0.0, Color32::from_black_alpha(160));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop local clone folder(s) to add",
                egui::FontId::proportional(22.0),
                Color32::WHITE,
            );
        }
    }
}
