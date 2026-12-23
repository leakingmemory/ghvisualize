// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

use serde::{Deserialize, Serialize};

/// A monitored local clone, as persisted in the config file.
///
/// The local path is the identity; host/owner/name are derived from the
/// clone's remote and re-resolved on every refresh.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RepoEntry {
    /// Top-level directory of the local clone.
    #[serde(default, alias = "local_path")]
    pub path: String,
    /// GitHub host, e.g. `github.com` or a GitHub Enterprise hostname.
    pub host: String,
    pub owner: String,
    pub name: String,
}

impl RepoEntry {
    pub fn key(&self) -> &str {
        &self.path
    }

    pub fn same_remote(&self, other: &RepoEntry) -> bool {
        self.host == other.host && self.owner == other.owner && self.name == other.name
    }

    pub fn display_name(&self) -> String {
        if self.host == "github.com" {
            format!("{}/{}", self.owner, self.name)
        } else {
            format!("{}:{}/{}", self.host, self.owner, self.name)
        }
    }

    pub fn web_url(&self, suffix: &str) -> String {
        format!(
            "https://{}/{}/{}{}",
            self.host, self.owner, self.name, suffix
        )
    }
}

/// Counts by severity. `unknown` collects anything that does not map to the four buckets.
#[derive(Debug, Clone, Default)]
pub struct SeverityCounts {
    pub critical: u32,
    pub high: u32,
    pub medium: u32,
    pub low: u32,
    pub unknown: u32,
}

impl SeverityCounts {
    pub fn add(&mut self, severity: &str) {
        match severity.to_ascii_lowercase().as_str() {
            "critical" => self.critical += 1,
            "high" | "error" => self.high += 1,
            "medium" | "moderate" | "warning" => self.medium += 1,
            "low" | "note" => self.low += 1,
            _ => self.unknown += 1,
        }
    }

    pub fn total(&self) -> u32 {
        self.critical + self.high + self.medium + self.low + self.unknown
    }
}

/// Result of a single section fetch; security endpoints are often unavailable
/// (feature disabled, missing token scope, no admin rights) and that should not
/// hide the rest of the row.
pub type Section<T> = Result<T, String>;

#[derive(Debug, Clone, Default)]
pub struct IssueSummary {
    pub open: u32,
    pub unassigned: u32,
}

#[derive(Debug, Clone, Default)]
pub struct PrSummary {
    pub open: u32,
    /// Opened by the signed-in user, by other people, and by bots.
    pub mine: u32,
    pub others: u32,
    pub bots: u32,
    /// Open pull requests that request a review from the signed-in user
    /// (directly or through a team).
    pub for_viewer: u32,
    /// Other people's non-draft pull requests that still need a review.
    pub others_review_required: u32,
    pub draft: u32,
    pub approved: u32,
    pub changes_requested: u32,
    pub review_required: u32,
    /// False when some pages could not be loaded; the counts are partial.
    pub complete: bool,
}

/// Who opened a pull request, relative to the signed-in user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AuthorKind {
    Viewer,
    #[default]
    Other,
    Bot,
}

#[derive(Debug, Clone, Default)]
pub struct LocalSummary {
    pub branch: String,
    pub dirty_files: u32,
    pub ahead: u32,
    pub behind: u32,
    /// The branch's upstream, e.g. `origin/master`; None without one.
    pub upstream: Option<String>,
    /// When the clone last fetched (the time of `FETCH_HEAD`, Unix
    /// seconds); None if it never did or the time cannot be read.
    pub last_fetch: Option<u64>,
}

/// A commit on a repository's default branch.
#[derive(Debug, Clone, Default)]
pub struct RecentCommit {
    pub oid: String,
    /// The first line of the message.
    pub headline: String,
    /// The author's GitHub login, or their git name without one.
    pub author: String,
    /// RFC 3339, as the API returns it.
    pub committed_at: String,
    /// Combined CI state, as for pull requests; None without checks.
    pub checks: Option<String>,
}

/// What the phones get beyond the window's counts: the most recently
/// updated open pull requests and the default branch's latest commits.
#[derive(Debug, Clone, Default)]
pub struct RepoDetails {
    pub default_branch: String,
    /// All open pull requests, of which `prs` are the most recently updated.
    pub open_prs: u32,
    pub prs: Vec<PullRequest>,
    pub commits: Vec<RecentCommit>,
}

#[derive(Debug, Clone)]
pub struct RepoStatus {
    pub issues: Section<IssueSummary>,
    pub prs: Section<PrSummary>,
    pub dependabot: Section<SeverityCounts>,
    pub code_scanning: Section<SeverityCounts>,
    pub secret_scanning: Section<u32>,
    pub local: Section<LocalSummary>,
    /// The entry as re-resolved from the clone's remote, if that succeeded.
    pub resolved: Option<RepoEntry>,
    /// Fetched only while phones are paired (see `repo_status.rs`).
    pub details: Option<Section<RepoDetails>>,
    pub fetched_at: std::time::SystemTime,
}

/// One open pull request as shown in the pull request dialog.
#[derive(Debug, Clone, Default)]
pub struct PullRequest {
    pub number: u64,
    /// GraphQL node id (for mutations such as enabling auto-merge).
    pub id: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub author_kind: AuthorKind,
    pub is_draft: bool,
    /// APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED, or None if no review is required.
    pub review_decision: Option<String>,
    /// MERGEABLE, CONFLICTING or UNKNOWN.
    pub mergeable: String,
    pub head_ref: String,
    /// Commit ids of the head and base branch tips.
    pub head_oid: String,
    pub base_oid: String,
    /// The head branch is in a fork.
    pub is_cross_repository: bool,
    pub base_ref: String,
    /// RFC 3339 timestamps as returned by the API.
    pub created_at: String,
    pub updated_at: String,
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
    pub comments: u32,
    /// (name, hex colour without '#')
    pub labels: Vec<(String, String)>,
    pub requested_reviewers: Vec<String>,
    /// Combined CI state of the head commit: SUCCESS, FAILURE, ERROR, PENDING,
    /// EXPECTED, or None when there are no checks.
    pub checks: Option<String>,
    /// GitHub's mergeStateStatus: CLEAN, HAS_HOOKS, UNSTABLE, BLOCKED, BEHIND,
    /// DIRTY, DRAFT or UNKNOWN.
    pub merge_state_status: String,
    /// Set when auto-merge is enabled.
    pub auto_merge: Option<crate::merge::AutoMerge>,
    /// The viewer may merge the base branch into the head branch.
    pub can_update_branch: bool,
}

/// The open pull requests of a repository and its merge settings.
#[derive(Debug, Clone, Default)]
pub struct PullRequestList {
    pub prs: Vec<PullRequest>,
    pub merge: crate::merge::MergeSettings,
    /// The signed-in user's login on this host.
    pub viewer: String,
}

/// A review comment thread attached to a pull request's diff.
#[derive(Debug, Clone, Default)]
pub struct ReviewThread {
    /// GraphQL node id (for resolving and replying).
    pub id: String,
    pub can_resolve: bool,
    pub can_unresolve: bool,
    pub can_reply: bool,
    pub path: String,
    /// Line in the new file (right side) or old file (left side) of the
    /// current diff; None for outdated threads and file-level comments.
    pub line: Option<u32>,
    /// First line of a multi-line comment.
    pub start_line: Option<u32>,
    /// The thread is on the old (left) side of the diff.
    pub left_side: bool,
    /// Commented on the whole file rather than a line.
    pub file_level: bool,
    pub is_resolved: bool,
    /// The code it was written on has changed since.
    pub is_outdated: bool,
    pub comments: Vec<ReviewComment>,
    /// Set for an agent's note or staged comment from a review draft.
    pub agent: Option<AgentRef>,
}

/// The draft item a thread was made from.
#[derive(Debug, Clone)]
pub struct AgentRef {
    pub id: String,
    pub kind: crate::agent::ItemKind,
    pub status: crate::agent::ItemStatus,
}

#[derive(Debug, Clone, Default)]
pub struct ReviewComment {
    /// GraphQL node id (for deleting and hiding).
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub url: String,
    pub can_delete: bool,
    pub can_minimize: bool,
    pub is_minimized: bool,
    /// Why it was hidden (lower case, e.g. "outdated"), when it is.
    pub minimized_reason: Option<String>,
}

/// A submitted review of a pull request.
#[derive(Debug, Clone, Default)]
pub struct Review {
    /// GraphQL node id (for dismissing).
    pub id: String,
    /// APPROVED, CHANGES_REQUESTED, COMMENTED or DISMISSED.
    pub state: String,
    pub author: String,
    pub body: String,
    pub submitted_at: String,
    pub url: String,
}

/// Seconds since the Unix epoch for an RFC 3339 UTC timestamp such as
/// `2026-12-16T14:49:01Z` (the format the GitHub API uses).
pub fn parse_utc_timestamp(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || !s.ends_with('Z') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(test)]
mod tests {
    use super::parse_utc_timestamp;

    #[test]
    fn parses_timestamps() {
        assert_eq!(parse_utc_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc_timestamp("2000-03-01T00:00:00Z"), Some(951868800));
        assert_eq!(
            parse_utc_timestamp("2026-12-16T14:49:01Z"),
            Some(1797432541)
        );
        assert_eq!(parse_utc_timestamp("not a date"), None);
    }
}
