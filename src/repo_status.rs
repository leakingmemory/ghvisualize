// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! The repository status the paired phones get: a compact snapshot of the
//! monitored repositories, made from what the app's window fetched.
//!
//! - **Pull requests:** the [`MAX_PRS`] most recently updated open ones of
//!   each repository, with author, review state, CI state and whether they
//!   merge cleanly, and how many are open in all.
//! - **Local clone:** branch, upstream, ahead/behind, uncommitted files and
//!   when it last fetched, from `git` in the clone (no fetch).
//! - **Recent commits:** the default branch's last [`MAX_COMMITS`] commits,
//!   with author and CI state.
//!
//! The app fetches the pull requests and commits with its refresh, in one
//! light GraphQL query per repository and only while phones are paired
//! ([`crate::backend::fetch_details`]). After each refresh it writes the
//! snapshot to `instance/repo-status.json` ([`path_in`]). The phone sync
//! (`phone_sync.rs`) sends that file when its content changed, so
//! `ghvisualize-agent phone-sync` sends what the app last saw and never
//! asks GitHub itself. The phone derives its "failing" view from it.
//!
//! Size bounds: at most [`MAX_REPOS`] repositories, [`MAX_PRS`] pull
//! requests and [`MAX_COMMITS`] commits each, titles cut to [`MAX_TITLE`]
//! characters. Times are Unix seconds; 0 means unknown.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{RepoEntry, RepoStatus, Section, parse_utc_timestamp};

pub const MAX_REPOS: usize = 50;
pub const MAX_PRS: usize = crate::backend::DETAIL_PRS;
pub const MAX_COMMITS: usize = crate::backend::DETAIL_COMMITS;
/// Characters of a pull request's or commit's title.
pub const MAX_TITLE: usize = 120;
/// The encoded snapshot's size at most: beyond it, fewer pull requests per
/// repository go along (the counts stay).
pub const MAX_BYTES: usize = 192 * 1024;
/// Characters of names (authors, branches) and error messages.
const MAX_NAME: usize = 60;
const MAX_ERROR: usize = 200;

/// The status of the monitored repositories, as the phone gets it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// When the app made it.
    pub at: u64,
    pub repos: Vec<RepoSnap>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoSnap {
    /// `owner/name`, or `host:owner/name` off github.com.
    pub name: String,
    /// The repository on GitHub.
    pub url: String,
    /// The local clone's directory.
    pub path: String,
    /// When its status was fetched.
    pub fetched_at: u64,
    /// Why the pull requests and commits are missing, when they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_branch: String,
    /// Open pull requests in all; `prs` has the most recently updated.
    #[serde(default)]
    pub open_prs: u32,
    #[serde(default)]
    pub prs: Vec<PrSnap>,
    /// The default branch's latest commits, newest first.
    #[serde(default)]
    pub commits: Vec<CommitSnap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<CloneSnap>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrSnap {
    pub number: u64,
    pub title: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub draft: bool,
    /// None when the repository requires no review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewState>,
    /// None without checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    #[serde(default)]
    pub mergeable: Mergeable,
    /// The head branch.
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CommitSnap {
    /// Abbreviated (12 hex digits).
    pub oid: String,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CloneSnap {
    /// The checked-out branch ("(detached)" when none).
    pub branch: String,
    /// E.g. `origin/master`; None without an upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default)]
    pub ahead: u32,
    #[serde(default)]
    pub behind: u32,
    /// Uncommitted and untracked files.
    #[serde(default)]
    pub dirty: u32,
    /// When the clone last fetched; None if it never did or the time
    /// cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fetch: Option<u64>,
    /// Why the clone's state is missing, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// GitHub's review decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// The combined CI state, as the pull request window shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Checks {
    /// SUCCESS.
    Success,
    /// FAILURE or ERROR.
    Failure,
    /// PENDING or EXPECTED.
    Pending,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mergeable {
    Mergeable,
    /// Has merge conflicts.
    Conflicting,
    /// GitHub has not worked it out (yet).
    #[default]
    Unknown,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Checks {
    /// From GitHub's status rollup state; None for none or an unknown state.
    pub fn from_github(state: Option<&str>) -> Option<Self> {
        match state? {
            "SUCCESS" => Some(Self::Success),
            "FAILURE" | "ERROR" => Some(Self::Failure),
            "PENDING" | "EXPECTED" => Some(Self::Pending),
            _ => None,
        }
    }
}

impl ReviewState {
    pub fn from_github(decision: Option<&str>) -> Option<Self> {
        match decision? {
            "APPROVED" => Some(Self::Approved),
            "CHANGES_REQUESTED" => Some(Self::ChangesRequested),
            "REVIEW_REQUIRED" => Some(Self::ReviewRequired),
            _ => None,
        }
    }
}

impl Mergeable {
    pub fn from_github(state: &str) -> Self {
        match state {
            "MERGEABLE" => Self::Mergeable,
            "CONFLICTING" => Self::Conflicting,
            _ => Self::Unknown,
        }
    }
}

/// `s` cut to `max` characters, ending with "…" when cut.
fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

fn time(rfc3339: &str) -> u64 {
    parse_utc_timestamp(rfc3339).map_or(0, |t| t.max(0) as u64)
}

fn unix(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl RepoSnap {
    /// A repository as the window last fetched it (`None`: not yet).
    pub fn new(repo: &RepoEntry, status: Option<&RepoStatus>) -> Self {
        let mut r = RepoSnap {
            name: repo.display_name(),
            url: repo.web_url(""),
            path: repo.path.clone(),
            ..RepoSnap::default()
        };
        let Some(status) = status else {
            r.error = Some("not loaded yet".into());
            return r;
        };
        r.fetched_at = unix(status.fetched_at);
        if let Ok(p) = &status.prs {
            r.open_prs = p.open;
        }
        match &status.details {
            Some(Ok(d)) => {
                r.default_branch = clip(&d.default_branch, MAX_NAME);
                r.open_prs = d.open_prs;
                r.prs = d
                    .prs
                    .iter()
                    .take(MAX_PRS)
                    .map(|p| PrSnap {
                        number: p.number,
                        title: clip(&p.title, MAX_TITLE),
                        author: clip(&p.author, MAX_NAME),
                        draft: p.is_draft,
                        review: ReviewState::from_github(p.review_decision.as_deref()),
                        checks: Checks::from_github(p.checks.as_deref()),
                        mergeable: Mergeable::from_github(&p.mergeable),
                        branch: clip(&p.head_ref, MAX_NAME),
                        updated_at: time(&p.updated_at),
                    })
                    .collect();
                r.commits = d
                    .commits
                    .iter()
                    .take(MAX_COMMITS)
                    .map(|c| CommitSnap {
                        oid: c.oid.chars().take(12).collect(),
                        title: clip(&c.headline, MAX_TITLE),
                        author: clip(&c.author, MAX_NAME),
                        at: time(&c.committed_at),
                        checks: Checks::from_github(c.checks.as_deref()),
                    })
                    .collect();
            }
            Some(Err(e)) => r.error = Some(clip(e, MAX_ERROR)),
            None => r.error = Some("not fetched (no phone was paired at the last refresh)".into()),
        }
        r.local = Some(clone_snap(&status.local));
        r
    }
}

fn clone_snap(local: &Section<crate::model::LocalSummary>) -> CloneSnap {
    match local {
        Ok(l) => CloneSnap {
            branch: clip(&l.branch, MAX_NAME),
            upstream: l.upstream.as_deref().map(|u| clip(u, MAX_NAME)),
            ahead: l.ahead,
            behind: l.behind,
            dirty: l.dirty_files,
            last_fetch: l.last_fetch,
            error: None,
        },
        Err(e) => CloneSnap {
            error: Some(clip(e, MAX_ERROR)),
            ..CloneSnap::default()
        },
    }
}

impl Snapshot {
    /// The snapshot of `repos` (in the window's order), made at `now`.
    pub fn new<'a>(
        repos: impl IntoIterator<Item = (&'a RepoEntry, Option<&'a RepoStatus>)>,
        now: u64,
    ) -> Self {
        let mut s = Self {
            at: now,
            repos: repos
                .into_iter()
                .take(MAX_REPOS)
                .map(|(r, s)| RepoSnap::new(r, s))
                .collect(),
        };
        s.fit(MAX_BYTES);
        s
    }

    fn size(&self) -> usize {
        serde_json::to_vec(self).map_or(0, |v| v.len())
    }

    /// Halve the pull requests (then the commits) each repository lists
    /// until the snapshot fits in `max` bytes.
    fn fit(&mut self, max: usize) {
        let mut prs = MAX_PRS;
        while self.size() > max && prs > 0 {
            prs /= 2;
            self.repos.iter_mut().for_each(|r| r.prs.truncate(prs));
        }
        let mut commits = MAX_COMMITS;
        while self.size() > max && commits > 0 {
            commits /= 2;
            self.repos
                .iter_mut()
                .for_each(|r| r.commits.truncate(commits));
        }
    }

    /// A digest of the content, leaving out when it was made and fetched:
    /// a refresh that found nothing new gives the same digest.
    pub fn digest(&self) -> String {
        let mut s = self.clone();
        s.at = 0;
        for r in &mut s.repos {
            r.fetched_at = 0;
        }
        let json = serde_json::to_vec(&s).expect("plain data serializes");
        Sha256::digest(&json)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// The snapshot's file in the instance directory.
pub fn path_in(state_dir: &Path) -> PathBuf {
    state_dir.join("repo-status.json")
}

/// The snapshot in `path`; None when there is none.
pub fn load(path: &Path) -> Result<Option<Snapshot>> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn save(path: &Path, snapshot: &Snapshot) -> Result<()> {
    crate::agent::write_atomic(path, serde_json::to_string(snapshot)?.as_bytes())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::*;
    use std::time::{Duration, UNIX_EPOCH};

    pub(crate) fn entry(name: &str) -> RepoEntry {
        RepoEntry {
            path: format!("/home/u/src/{name}"),
            host: "github.com".into(),
            owner: "o".into(),
            name: name.into(),
        }
    }

    pub(crate) fn status(at: u64, details: Section<RepoDetails>) -> RepoStatus {
        RepoStatus {
            issues: Ok(IssueSummary::default()),
            prs: Ok(PrSummary {
                open: 3,
                ..PrSummary::default()
            }),
            dependabot: Err("not enabled".into()),
            code_scanning: Err("not enabled".into()),
            secret_scanning: Ok(0),
            local: Ok(LocalSummary {
                branch: "master".into(),
                dirty_files: 2,
                ahead: 1,
                behind: 0,
                upstream: Some("origin/master".into()),
                last_fetch: Some(1_797_000_000),
            }),
            resolved: None,
            details: Some(details),
            fetched_at: UNIX_EPOCH + Duration::from_secs(at),
        }
    }

    pub(crate) fn details() -> RepoDetails {
        RepoDetails {
            default_branch: "master".into(),
            open_prs: 3,
            prs: vec![
                PullRequest {
                    number: 7,
                    title: "Fix the \"flaky\" test ✓".into(),
                    author: "alice".into(),
                    review_decision: Some("APPROVED".into()),
                    checks: Some("ERROR".into()),
                    mergeable: "MERGEABLE".into(),
                    head_ref: "fix-flaky".into(),
                    updated_at: "2026-12-20T10:00:00Z".into(),
                    ..PullRequest::default()
                },
                PullRequest {
                    number: 8,
                    title: "x".repeat(300),
                    author: "dependabot[bot]".into(),
                    is_draft: true,
                    review_decision: None,
                    checks: None,
                    mergeable: "CONFLICTING".into(),
                    head_ref: "deps".into(),
                    updated_at: "2026-12-19T10:00:00Z".into(),
                    ..PullRequest::default()
                },
            ],
            commits: vec![RecentCommit {
                oid: "f728ddc0123456789abcdef0123456789abcdef0".into(),
                headline: "Select and copy text".into(),
                author: "sigsegv".into(),
                committed_at: "2026-12-22T09:00:00Z".into(),
                checks: Some("SUCCESS".into()),
            }],
        }
    }

    #[test]
    fn a_snapshot_of_what_the_window_fetched() {
        let (a, b, c) = (entry("a"), entry("b"), entry("c"));
        let sa = status(1_797_400_000, Ok(details()));
        let sb = status(1_797_400_000, Err("HTTP 502".into()));
        let s = Snapshot::new(
            [(&a, Some(&sa)), (&b, Some(&sb)), (&c, None)],
            1_797_400_010,
        );
        assert_eq!(s.at, 1_797_400_010);
        let r = &s.repos[0];
        assert_eq!(
            (r.name.as_str(), r.url.as_str(), r.path.as_str()),
            ("o/a", "https://github.com/o/a", "/home/u/src/a")
        );
        assert_eq!((r.fetched_at, r.open_prs), (1_797_400_000, 3));
        assert_eq!(r.prs[0].checks, Some(Checks::Failure)); // ERROR
        assert_eq!(r.prs[0].review, Some(ReviewState::Approved));
        assert_eq!(r.prs[0].updated_at, 1_797_760_800);
        assert_eq!(r.prs[1].mergeable, Mergeable::Conflicting);
        assert!(r.prs[1].draft);
        // Long titles are cut.
        assert_eq!(r.prs[1].title.chars().count(), MAX_TITLE);
        assert!(r.prs[1].title.ends_with('…'));
        assert_eq!(r.commits[0].oid, "f728ddc01234");
        assert_eq!(r.commits[0].checks, Some(Checks::Success));
        let l = r.local.as_ref().unwrap();
        assert_eq!((l.ahead, l.behind, l.dirty), (1, 0, 2));
        assert_eq!(l.upstream.as_deref(), Some("origin/master"));
        // GitHub failed: the counts and the clone are still there.
        let r = &s.repos[1];
        assert_eq!(r.error.as_deref(), Some("HTTP 502"));
        assert!(r.prs.is_empty());
        assert_eq!(r.open_prs, 3);
        assert!(r.local.is_some());
        assert_eq!(s.repos[2].error.as_deref(), Some("not loaded yet"));
    }

    #[test]
    fn the_digest_ignores_when_only() {
        let a = entry("a");
        let s1 = Snapshot::new([(&a, Some(&status(100, Ok(details()))))], 110);
        let s2 = Snapshot::new([(&a, Some(&status(900, Ok(details()))))], 910);
        assert_eq!(s1.digest(), s2.digest());
        let mut d = details();
        d.prs[0].checks = Some("SUCCESS".into());
        let s3 = Snapshot::new([(&a, Some(&status(900, Ok(d))))], 910);
        assert_ne!(s1.digest(), s3.digest());
    }

    #[test]
    fn bounded_in_size() {
        let repos: Vec<RepoEntry> = (0..80).map(|i| entry(&format!("r{i}"))).collect();
        let mut d = details();
        d.prs = (0..100)
            .map(|n| PullRequest {
                number: n,
                title: "t".repeat(500),
                author: "a".repeat(500),
                head_ref: "b".repeat(500),
                ..PullRequest::default()
            })
            .collect();
        d.commits = vec![d.commits[0].clone(); 50];
        let st = status(1, Ok(d));
        // A few repositories keep everything, each item cut to size.
        let s = Snapshot::new(repos.iter().take(3).map(|r| (r, Some(&st))), 2);
        assert!(s.repos.iter().all(|r| r.prs.len() == MAX_PRS));
        assert!(s.repos.iter().all(|r| r.commits.len() == MAX_COMMITS));
        let pr = &s.repos[0].prs[0];
        assert_eq!(
            (
                pr.title.chars().count(),
                pr.author.chars().count(),
                pr.branch.chars().count()
            ),
            (MAX_TITLE, MAX_NAME, MAX_NAME)
        );
        // Many repositories list fewer pull requests, but all of them are
        // there with their counts.
        let s = Snapshot::new(repos.iter().map(|r| (r, Some(&st))), 2);
        assert_eq!(s.repos.len(), MAX_REPOS);
        assert!(s.size() <= MAX_BYTES, "{}", s.size());
        assert!(s.repos.iter().all(|r| r.open_prs == 3));
        let listed = s.repos[0].prs.len();
        assert!(listed > 0 && listed < MAX_PRS, "{listed}");
    }

    #[test]
    fn saved_and_loaded() {
        let dir = std::env::temp_dir().join(format!(
            "ghvisualize-repo-status-test-{}",
            std::process::id()
        ));
        let path = path_in(&dir);
        assert_eq!(load(&path).unwrap(), None);
        let a = entry("a");
        let s = Snapshot::new([(&a, Some(&status(100, Ok(details()))))], 110);
        save(&path, &s).unwrap();
        assert_eq!(load(&path).unwrap(), Some(s));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
