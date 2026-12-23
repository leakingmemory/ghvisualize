// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Review drafts: what an agent (through `ghvisualize-agent`) recommends for a
//! pull request, kept in a local JSON file per pull request until someone
//! reviews it in the app and decides what to post.
//!
//! A draft holds notes for the reviewer (never posted), comments staged for
//! posting on lines of the diff, and an overall verdict.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::diff::{Diff, LineKind};
use crate::model::RepoEntry;

pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReviewDraft {
    pub version: u32,
    pub host: String,
    pub owner: String,
    pub name: String,
    pub number: u64,
    /// The pull request's title when the agent last wrote the draft.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The overall recommendation, if the agent gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    #[serde(default)]
    pub items: Vec<DraftItem>,
    /// What the reviewer did with the last recommendation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    /// Number used for the next item's id.
    #[serde(default)]
    pub next_id: u32,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerdictKind {
    /// Approve without a comment.
    Approve,
    ApproveWithComment,
    RequestChanges,
}

impl VerdictKind {
    pub const ALL: [VerdictKind; 3] = [
        VerdictKind::Approve,
        VerdictKind::ApproveWithComment,
        VerdictKind::RequestChanges,
    ];

    pub fn name(self) -> &'static str {
        match self {
            VerdictKind::Approve => "approve",
            VerdictKind::ApproveWithComment => "approve-with-comment",
            VerdictKind::RequestChanges => "request-changes",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VerdictKind::Approve => "Approve",
            VerdictKind::ApproveWithComment => "Approve with comment",
            VerdictKind::RequestChanges => "Request changes",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub kind: VerdictKind,
    /// The review text (empty for a plain approval).
    #[serde(default)]
    pub body: String,
    /// The head commit the agent reviewed.
    pub commit: String,
    #[serde(default)]
    pub created_at: String,
}

/// How a draft was settled: by a review posted from ghvisualize, or by
/// something that happened on GitHub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// APPROVE, COMMENT or REQUEST_CHANGES for a review posted from
    /// ghvisualize; "reviewed on GitHub (<state>)", "merged" or "closed"
    /// otherwise.
    pub action: String,
    /// The verdict the agent had recommended, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<VerdictKind>,
    /// The posted review, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemKind {
    /// A remark for the reviewer; never posted.
    Note,
    /// A comment staged for posting on the pull request.
    Comment,
}

/// The side of the diff a line number refers to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Side {
    /// The new file: added and unchanged lines.
    #[default]
    New,
    /// The old file: removed lines.
    Old,
}

impl Side {
    /// The REST API's `side` value.
    pub fn api_name(self) -> &'static str {
        match self {
            Side::New => "RIGHT",
            Side::Old => "LEFT",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemStatus {
    /// Staged comments: to be posted with the next review. Notes: shown.
    #[default]
    Pending,
    /// Left out of the review by the user.
    Skipped,
    /// Posted to GitHub.
    Posted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftItem {
    /// "n1", "c2", …: unique within the draft.
    pub id: String,
    pub kind: ItemKind,
    /// File path in the new version (old version for removed files). None for
    /// a general note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The (last) line the item is about. None: the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// First line of a range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default)]
    pub side: Side,
    pub body: String,
    /// The head commit the line numbers refer to.
    pub commit: String,
    #[serde(default)]
    pub status: ItemStatus,
    #[serde(default)]
    pub created_at: String,
}

impl DraftItem {
    /// "path:12", "path:10-12 (old)", "path", or "general".
    pub fn location(&self) -> String {
        let Some(path) = &self.path else {
            return "general".to_string();
        };
        let side = if self.side == Side::Old { " (old)" } else { "" };
        match (self.start_line, self.line) {
            (Some(s), Some(l)) if s != l => format!("{path}:{s}-{l}{side}"),
            (_, Some(l)) => format!("{path}:{l}{side}"),
            _ => path.clone(),
        }
    }
}

impl ReviewDraft {
    pub fn new(repo: &RepoEntry, number: u64) -> Self {
        Self {
            version: FORMAT_VERSION,
            host: repo.host.clone(),
            owner: repo.owner.clone(),
            name: repo.name.clone(),
            number,
            next_id: 1,
            ..Self::default()
        }
    }

    /// Add an item and return its id.
    pub fn add(&mut self, mut item: DraftItem) -> String {
        let prefix = match item.kind {
            ItemKind::Note => "n",
            ItemKind::Comment => "c",
        };
        self.next_id = self.next_id.max(1);
        item.id = format!("{prefix}{}", self.next_id);
        self.next_id += 1;
        let id = item.id.clone();
        self.items.push(item);
        id
    }

    pub fn item_mut(&mut self, id: &str) -> Option<&mut DraftItem> {
        self.items.iter_mut().find(|i| i.id == id)
    }

    pub fn is_empty(&self) -> bool {
        self.verdict.is_none() && self.items.is_empty()
    }

    /// A review was posted: the comments in `posted` are marked posted, every
    /// other staged comment left out, and the verdict replaced by the outcome
    /// (whatever the reviewer chose, recommended or not).
    pub fn record_submission(&mut self, posted: &[String], event: &str, url: &str) {
        for i in &mut self.items {
            if i.kind != ItemKind::Comment || i.status == ItemStatus::Posted {
                continue;
            }
            i.status = if posted.contains(&i.id) {
                ItemStatus::Posted
            } else {
                ItemStatus::Skipped
            };
        }
        self.settle(event, Some(url).filter(|u| !u.is_empty()));
    }

    /// The pull request was dealt with outside ghvisualize (reviewed on
    /// GitHub, merged or closed): nothing waits for a decision any more.
    pub fn settle_elsewhere(&mut self, action: &str, url: Option<&str>) {
        for i in &mut self.items {
            if i.kind == ItemKind::Comment && i.status == ItemStatus::Pending {
                i.status = ItemStatus::Skipped;
            }
        }
        self.settle(action, url);
    }

    fn settle(&mut self, action: &str, url: Option<&str>) {
        self.outcome = Some(Outcome {
            action: action.to_string(),
            recommended: self.verdict.take().map(|v| v.kind),
            url: url.map(String::from),
            at: now_utc(),
        });
    }

    /// Settle the draft if GitHub shows it was dealt with: the pull request
    /// was merged or closed, or the reviewer submitted a review there after
    /// the open decision was asked for. `viewer_reviews` holds (submitted at,
    /// state, URL). Returns true when the draft changed.
    pub fn settle_from_github(
        &mut self,
        pr_state: &str,
        viewer_reviews: &[(String, String, String)],
    ) -> bool {
        let Some(since) = self
            .open_since()
            .and_then(crate::model::parse_utc_timestamp)
        else {
            return false;
        };
        match pr_state {
            "MERGED" => self.settle_elsewhere("merged", None),
            "CLOSED" => self.settle_elsewhere("closed", None),
            _ => {
                let newer = viewer_reviews
                    .iter()
                    .filter(|(at, _, _)| {
                        crate::model::parse_utc_timestamp(at).is_some_and(|t| t >= since)
                    })
                    .max_by(|a, b| a.0.cmp(&b.0));
                let Some((_, state, url)) = newer else {
                    return false;
                };
                let state = state.to_lowercase().replace('_', " ");
                self.settle_elsewhere(
                    &format!("reviewed on GitHub ({state})"),
                    Some(url).filter(|u| !u.is_empty()).map(String::as_str),
                );
            }
        }
        true
    }

    /// When the decision that is still open was asked for: the verdict's or
    /// the newest pending comment's time. None when nothing is open.
    pub fn open_since(&self) -> Option<&str> {
        if !self.needs_decision() {
            return None;
        }
        self.verdict
            .iter()
            .map(|v| v.created_at.as_str())
            .chain(
                self.items
                    .iter()
                    .filter(|i| i.kind == ItemKind::Comment && i.status == ItemStatus::Pending)
                    .map(|i| i.created_at.as_str()),
            )
            .filter(|t| !t.is_empty())
            .min()
    }

    /// Something waits for the reviewer's decision: a verdict, or staged
    /// comments that are neither posted nor left out.
    pub fn needs_decision(&self) -> bool {
        self.verdict.is_some()
            || self
                .items
                .iter()
                .any(|i| i.kind == ItemKind::Comment && i.status == ItemStatus::Pending)
    }
}

/// Every draft in the drafts directory, with its file. Unreadable files are
/// skipped.
pub fn list_drafts() -> Vec<(PathBuf, ReviewDraft)> {
    reviews_dir()
        .map(|base| list_drafts_in(&base))
        .unwrap_or_default()
}

fn list_drafts_in(base: &Path) -> Vec<(PathBuf, ReviewDraft)> {
    let dirs = |p: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n != "cache"))
            .collect()
    };
    let mut out = Vec::new();
    for host in dirs(base) {
        for owner in dirs(&host) {
            for name in dirs(&owner) {
                for e in std::fs::read_dir(&name).into_iter().flatten().flatten() {
                    let p = e.path();
                    let is_draft = p.extension().is_some_and(|x| x == "json")
                        && p.file_stem()
                            .and_then(|s| s.to_str())
                            .is_some_and(|s| s.parse::<u64>().is_ok());
                    if !is_draft {
                        continue;
                    }
                    if let Ok(Some(d)) = load(&p) {
                        out.push((p, d));
                    }
                }
            }
        }
    }
    out
}

/// Where drafts are kept. `GHVISUALIZE_REVIEWS_DIR` overrides it. Inside
/// Flatpak, use the host's data directory (the app has host file access) so
/// the app and a `ghvisualize-agent` run outside the sandbox share drafts.
pub fn reviews_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("GHVISUALIZE_REVIEWS_DIR") {
        return Some(PathBuf::from(d));
    }
    data_dir().map(|d| d.join("reviews"))
}

/// ghvisualize's data directory, shared by the app and ghvisualize-agent.
/// Inside Flatpak, the host's (the app has host file access) so the app and
/// a ghvisualize-agent run outside the sandbox see the same files.
pub fn data_dir() -> Option<PathBuf> {
    if Path::new("/.flatpak-info").exists() {
        let data = std::env::var_os("HOST_XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))?;
        return Some(data.join("ghvisualize"));
    }
    directories::ProjectDirs::from("", "", "ghvisualize").map(|d| d.data_dir().to_path_buf())
}

fn repo_dir(host: &str, owner: &str, name: &str) -> Result<PathBuf> {
    let base = reviews_dir().context("no data directory for review drafts")?;
    // Names come from git remotes; keep them from escaping the directory.
    for part in [host, owner, name] {
        if part.is_empty() || part.contains(['/', '\\']) || part.starts_with('.') {
            bail!("unexpected repository name part {part:?}");
        }
    }
    Ok(base.join(host).join(owner).join(name))
}

pub fn draft_path(repo: &RepoEntry, number: u64) -> Result<PathBuf> {
    Ok(repo_dir(&repo.host, &repo.owner, &repo.name)?.join(format!("{number}.json")))
}

/// A cache file of `ghvisualize-agent` for a repository.
pub fn cache_path(repo: &RepoEntry, name: &str) -> Result<PathBuf> {
    Ok(repo_dir(&repo.host, &repo.owner, &repo.name)?
        .join("cache")
        .join(name))
}

/// Where the diff of a commit is cached for line checks.
pub fn diff_cache_path(repo: &RepoEntry, number: u64, commit: &str) -> Result<PathBuf> {
    if !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("unexpected commit id {commit:?}");
    }
    Ok(repo_dir(&repo.host, &repo.owner, &repo.name)?
        .join("cache")
        .join(format!("{number}-{commit}.diff")))
}

/// Load a draft; Ok(None) when there is none.
pub fn load(path: &Path) -> Result<Option<ReviewDraft>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let d: ReviewDraft =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if d.version > FORMAT_VERSION {
        bail!(
            "{} is from a newer ghvisualize (format {})",
            path.display(),
            d.version
        );
    }
    Ok(Some(d))
}

/// Save a draft, replacing the file in one step so a reader never sees half
/// of it. An empty draft removes the file.
pub fn save(path: &Path, draft: &mut ReviewDraft) -> Result<()> {
    if draft.is_empty() {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("removing {}", path.display()));
            }
            _ => return Ok(()),
        }
    }
    draft.version = FORMAT_VERSION;
    draft.updated_at = now_utc();
    write_atomic(path, serde_json::to_string_pretty(draft)?.as_bytes())
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, data).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

/// Reserve the next free id `<prefix><n>` in `dir` (after `after`) by
/// creating its empty `<id>.json` file, so two writers never share an id.
/// The caller then saves the content; readers skip the empty file meanwhile.
pub fn claim_numbered_file(dir: &Path, prefix: &str, after: u64) -> Result<(String, PathBuf)> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut n = after;
    loop {
        n += 1;
        let id = format!("{prefix}{n}");
        let path = dir.join(format!("{id}.json"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok((id, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        }
    }
}

/// A lock older than this was left by a process that died while holding it.
const STALE_LOCK: std::time::Duration = std::time::Duration::from_secs(30);

/// Run `f` while holding the lock `<path>.lock`, so read-modify-write cycles
/// of the app and of several agents on the same file never interleave. The
/// lock file is created with `create_new`, which only one process can do;
/// the others retry for up to 10 seconds. A lock older than 30 seconds is
/// taken to be left over from a crash and broken.
pub fn with_lock<T>(path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    with_lock_for(path, std::time::Duration::from_secs(10), STALE_LOCK, f)
}

/// [`with_lock`], waiting at most `wait` for the lock and breaking one
/// older than `stale`.
pub fn with_lock_for<T>(
    path: &Path,
    wait: std::time::Duration,
    stale: std::time::Duration,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let lock = path.with_extension("lock");
    let started = std::time::Instant::now();
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
        {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let is_stale = std::fs::metadata(&lock)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > stale);
                if is_stale {
                    let _ = std::fs::remove_file(&lock);
                    continue;
                }
                if started.elapsed() > wait {
                    bail!("{} is locked by another process", path.display());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => return Err(e).with_context(|| format!("locking {}", path.display())),
        }
    }
    let result = f();
    let _ = std::fs::remove_file(&lock);
    result
}

/// The current time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_utc(secs)
}

pub fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Check that `path` and the line range exist in the pull request's diff, on
/// the given side, within one hunk: GitHub only accepts review comments on
/// lines the diff shows.
pub fn check_line(
    diff: &Diff,
    path: &str,
    line: u32,
    start_line: Option<u32>,
    side: Side,
) -> Result<()> {
    let Some(file) = diff
        .files
        .iter()
        .find(|f| f.new_path == path || f.old_path == path)
    else {
        bail!(
            "{path} is not changed by this pull request; `ghvisualize-agent show` lists the \
             changed files"
        );
    };
    let on_side = |l: &crate::diff::DiffLine, n: u32| match side {
        Side::New => l.kind != LineKind::Removed && l.new_no == Some(n),
        Side::Old => l.kind != LineKind::Added && l.old_no == Some(n),
    };
    let start = start_line.unwrap_or(line);
    if start > line {
        bail!("the start line {start} comes after the line {line}");
    }
    for h in &file.hunks {
        if h.lines.iter().any(|l| on_side(l, line)) {
            if h.lines.iter().any(|l| on_side(l, start)) {
                return Ok(());
            }
            bail!(
                "lines {start}-{line} of {path} are not in one hunk of the diff; \
                 a comment can only span lines of one hunk"
            );
        }
    }
    let which = match side {
        Side::New => "new",
        Side::Old => "old",
    };
    bail!(
        "{which} line {line} of {path} is not in the diff. Comments go on lines the diff \
         shows: added or unchanged lines (new numbers), or removed lines with --side old \
         (old numbers). `ghvisualize-agent show` prints them."
    )
}

/// The diff as text for an agent: a header per file and each line with its
/// old and new line numbers, so comments can name lines exactly.
pub fn format_numbered_diff(diff: &Diff) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for f in &diff.files {
        let status = match f.status {
            crate::diff::FileStatus::Added => "added",
            crate::diff::FileStatus::Deleted => "deleted",
            crate::diff::FileStatus::Renamed => "renamed",
            crate::diff::FileStatus::Modified => "modified",
        };
        let _ = write!(out, "### {} ({status}", f.path());
        if f.status == crate::diff::FileStatus::Renamed {
            let _ = write!(out, " from {}", f.old_path);
        }
        let _ = writeln!(out, ", +{} -{})", f.additions(), f.deletions());
        if f.binary {
            let _ = writeln!(out, "(binary file)");
        }
        for h in &f.hunks {
            let _ = writeln!(out, "{}", h.header);
            for l in &h.lines {
                let num = |n: Option<u32>| n.map(|n| format!("{n:>5}")).unwrap_or("     ".into());
                let marker = match l.kind {
                    LineKind::Added => '+',
                    LineKind::Removed => '-',
                    LineKind::Context => ' ',
                    LineKind::NoNewline => '\\',
                };
                let _ = writeln!(
                    out,
                    "{} {} {marker} {}",
                    num(l.old_no),
                    num(l.new_no),
                    l.text
                );
            }
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::parse;

    const DIFF: &str = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 one
-two
+TWO
 three
@@ -20,2 +20,3 @@
 twenty
+new
 twentyone
";

    #[test]
    fn checks_lines() {
        let d = parse(DIFF);
        assert!(check_line(&d, "src/a.rs", 2, None, Side::New).is_ok());
        assert!(check_line(&d, "src/a.rs", 1, None, Side::New).is_ok());
        assert!(check_line(&d, "src/a.rs", 2, None, Side::Old).is_ok());
        assert!(check_line(&d, "src/a.rs", 1, Some(3), Side::New).is_err());
        assert!(check_line(&d, "src/a.rs", 3, Some(1), Side::New).is_ok());
        // Not in one hunk.
        assert!(check_line(&d, "src/a.rs", 21, Some(2), Side::New).is_err());
        // Line not in the diff.
        assert!(check_line(&d, "src/a.rs", 10, None, Side::New).is_err());
        // The second hunk's old side ends at 21.
        assert!(check_line(&d, "src/a.rs", 21, None, Side::Old).is_ok());
        assert!(check_line(&d, "src/a.rs", 22, None, Side::Old).is_err());
        assert!(check_line(&d, "other.rs", 1, None, Side::New).is_err());
    }

    #[test]
    fn lists_drafts_that_need_a_decision() {
        let base = std::env::temp_dir().join(format!("ghvisualize-test-{}", std::process::id()));
        let repo = RepoEntry {
            path: String::new(),
            host: "github.com".into(),
            owner: "o".into(),
            name: "r".into(),
        };
        let dir = base.join("github.com/o/r");
        let mut with_verdict = ReviewDraft::new(&repo, 1);
        with_verdict.verdict = Some(Verdict {
            kind: VerdictKind::Approve,
            body: String::new(),
            commit: "c".into(),
            created_at: String::new(),
        });
        save(&dir.join("1.json"), &mut with_verdict).unwrap();
        let mut notes_only = ReviewDraft::new(&repo, 2);
        notes_only.add(DraftItem {
            id: String::new(),
            kind: ItemKind::Note,
            path: None,
            line: None,
            start_line: None,
            side: Side::New,
            body: "n".into(),
            commit: "c".into(),
            status: ItemStatus::Pending,
            created_at: String::new(),
        });
        save(&dir.join("2.json"), &mut notes_only).unwrap();
        // Caches and other files are not drafts.
        write_atomic(&dir.join("cache/prs.json"), b"{}").unwrap();
        write_atomic(&dir.join("notes.json"), b"{}").unwrap();

        let mut found = list_drafts_in(&base);
        found.sort_by_key(|(_, d)| d.number);
        let numbers: Vec<u64> = found.iter().map(|(_, d)| d.number).collect();
        assert_eq!(numbers, vec![1, 2]);
        assert!(found[0].1.needs_decision());
        assert!(!found[1].1.needs_decision());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn settles_drafts() {
        let repo = RepoEntry {
            path: String::new(),
            host: "h".into(),
            owner: "o".into(),
            name: "r".into(),
        };
        let item = |kind| DraftItem {
            id: String::new(),
            kind,
            path: Some("a.rs".into()),
            line: Some(1),
            start_line: None,
            side: Side::New,
            body: "x".into(),
            commit: "c".into(),
            status: ItemStatus::Pending,
            created_at: "2026-12-17T10:00:00Z".into(),
        };
        let fresh = || {
            let mut d = ReviewDraft::new(&repo, 1);
            d.add(item(ItemKind::Comment)); // c1: posted
            d.add(item(ItemKind::Comment)); // c2: unticked in the dialog
            d.add(item(ItemKind::Note)); // n3
            d.verdict = Some(Verdict {
                kind: VerdictKind::RequestChanges,
                body: "b".into(),
                commit: "c".into(),
                created_at: "2026-12-17T09:00:00Z".into(),
            });
            d
        };

        let mut d = fresh();
        assert!(d.needs_decision());
        assert_eq!(d.open_since(), Some("2026-12-17T09:00:00Z"));
        // The reviewer approved although the agent recommended changes.
        d.record_submission(&["c1".to_string()], "APPROVE", "https://x");
        assert!(!d.needs_decision());
        assert_eq!(d.open_since(), None);
        assert_eq!(d.items[0].status, ItemStatus::Posted);
        assert_eq!(d.items[1].status, ItemStatus::Skipped);
        assert_eq!(d.items[2].status, ItemStatus::Pending);
        let o = d.outcome.as_ref().unwrap();
        assert_eq!(o.action, "APPROVE");
        assert_eq!(o.recommended, Some(VerdictKind::RequestChanges));
        assert_eq!(o.url.as_deref(), Some("https://x"));

        let mut d = fresh();
        d.settle_elsewhere("merged", None);
        assert!(!d.needs_decision());
        assert!(
            d.items
                .iter()
                .all(|i| i.kind == ItemKind::Note || i.status == ItemStatus::Skipped)
        );
        assert_eq!(d.outcome.unwrap().action, "merged");
    }

    #[test]
    fn settles_from_github() {
        let repo = RepoEntry {
            path: String::new(),
            host: "h".into(),
            owner: "o".into(),
            name: "r".into(),
        };
        let fresh = || {
            let mut d = ReviewDraft::new(&repo, 1);
            d.verdict = Some(Verdict {
                kind: VerdictKind::Approve,
                body: String::new(),
                commit: "c".into(),
                created_at: "2026-12-17T10:00:00Z".into(),
            });
            d
        };
        let review = |at: &str, state: &str| (at.to_string(), state.to_string(), "u".to_string());

        // Still open, and your only review is older than the draft.
        let mut d = fresh();
        assert!(!d.settle_from_github("OPEN", &[review("2026-12-17T09:00:00Z", "APPROVED")]));
        assert!(d.needs_decision());
        // You reviewed on GitHub afterwards (differently from the advice).
        assert!(d.settle_from_github(
            "OPEN",
            &[
                review("2026-12-17T09:00:00Z", "APPROVED"),
                review("2026-12-17T11:00:00Z", "CHANGES_REQUESTED"),
            ]
        ));
        assert!(!d.needs_decision());
        assert_eq!(
            d.outcome.as_ref().unwrap().action,
            "reviewed on GitHub (changes requested)"
        );
        // Nothing open any more: nothing to settle.
        assert!(!d.settle_from_github("MERGED", &[]));

        let mut d = fresh();
        assert!(d.settle_from_github("CLOSED", &[]));
        assert_eq!(d.outcome.unwrap().action, "closed");
    }

    #[test]
    fn formats_times() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_797_472_861), "2026-12-17T02:01:01Z");
        let t = now_utc();
        assert_eq!(
            crate::model::parse_utc_timestamp(&t).map(format_utc),
            Some(t)
        );
    }

    #[test]
    fn numbers_items_and_round_trips() {
        let repo = RepoEntry {
            path: "/x".into(),
            host: "github.com".into(),
            owner: "o".into(),
            name: "r".into(),
        };
        let mut d = ReviewDraft::new(&repo, 7);
        let item = DraftItem {
            id: String::new(),
            kind: ItemKind::Comment,
            path: Some("src/a.rs".into()),
            line: Some(3),
            start_line: Some(1),
            side: Side::New,
            body: "Why?".into(),
            commit: "abc".into(),
            status: ItemStatus::Pending,
            created_at: String::new(),
        };
        assert_eq!(d.add(item.clone()), "c1");
        assert_eq!(
            d.add(DraftItem {
                kind: ItemKind::Note,
                path: None,
                ..item
            }),
            "n2"
        );
        assert_eq!(d.items[0].location(), "src/a.rs:1-3");
        assert_eq!(d.items[1].location(), "general");
        d.verdict = Some(Verdict {
            kind: VerdictKind::ApproveWithComment,
            body: "Fine".into(),
            commit: "abc".into(),
            created_at: String::new(),
        });
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains("\"approve-with-comment\""));
        let back: ReviewDraft = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
    }
}
