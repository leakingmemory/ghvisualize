// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! The `repos` and `prs` commands: the repositories ghvisualize monitors and
//! their open pull requests, with what is fetched from GitHub cached for a
//! while so repeated calls are quick.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use ghvisualize::model::{AuthorKind, PullRequestList, RepoEntry, parse_utc_timestamp};
use ghvisualize::{agent, backend, config, stack};
use serde::{Deserialize, Serialize};

/// How old cached data may be before it is fetched again, by default.
pub const DEFAULT_MAX_AGE: i64 = 600;

#[derive(Serialize, Deserialize)]
struct Cached<T> {
    /// Seconds since the Unix epoch.
    fetched_at: i64,
    data: T,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Load a cache file if it is at most `max_age` seconds old.
fn load_cache<T: for<'de> Deserialize<'de>>(path: &Path, max_age: i64) -> Option<Cached<T>> {
    let c: Cached<T> = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    (now() - c.fetched_at <= max_age).then_some(c)
}

fn store_cache<T: Serialize>(path: &Path, data: T) -> Cached<T> {
    let c = Cached {
        fetched_at: now(),
        data,
    };
    if let Ok(json) = serde_json::to_vec(&c) {
        // A cache that cannot be written only costs a fetch next time.
        let _ = agent::write_atomic(path, &json);
    }
    c
}

/// "3 min ago" for a Unix time.
pub fn ago(t: i64) -> String {
    let d = (now() - t).max(0);
    match d {
        0..60 => "just now".to_string(),
        60..3600 => format!("{} min ago", d / 60),
        3600..86_400 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86_400),
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct RepoCounts {
    pub open_issues: u32,
    pub open_prs: u32,
    /// Open pull requests by who opened them.
    pub others: u32,
    pub mine: u32,
    pub bots: u32,
    /// Open pull requests that request a review from the signed-in user.
    pub review_requested: u32,
    /// False when some pages failed to load and the counts are partial.
    pub complete: bool,
}

#[derive(Serialize)]
pub struct RepoInfo {
    /// "owner/name", as -R takes it.
    pub repo: String,
    pub host: String,
    pub path: String,
    /// The ghvisualize configuration that lists it.
    pub config: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counts: Option<RepoCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn fetch_counts(repo: &RepoEntry) -> Result<RepoCounts, String> {
    let (issues, prs) = backend::fetch_issues_and_prs(repo);
    let (issues, prs) = (issues?, prs?);
    Ok(RepoCounts {
        open_issues: issues.open,
        open_prs: prs.open,
        others: prs.others,
        mine: prs.mine,
        bots: prs.bots,
        review_requested: prs.for_viewer,
        complete: prs.complete,
    })
}

/// The repositories ghvisualize monitors, with counts unless `counts` is
/// false. Counts older than `max_age` seconds are fetched again, in parallel.
pub fn repos(counts: bool, max_age: i64) -> Result<Vec<RepoInfo>> {
    let known = config::known_repos();
    let infos = std::thread::scope(|s| {
        let handles: Vec<_> = known
            .iter()
            .map(|(r, cfg)| {
                s.spawn(move || {
                    // The clone's remote is the truth; the config may be stale.
                    let repo = backend::resolve_clone(Path::new(&r.path)).unwrap_or(r.clone());
                    let mut info = RepoInfo {
                        repo: format!("{}/{}", repo.owner, repo.name),
                        host: repo.host.clone(),
                        path: repo.path.clone(),
                        config: cfg.display().to_string(),
                        counts: None,
                        fetched_at: None,
                        error: None,
                    };
                    if !counts {
                        return info;
                    }
                    let cache = match agent::cache_path(&repo, "counts.json") {
                        Ok(p) => p,
                        Err(e) => {
                            info.error = Some(format!("{e:#}"));
                            return info;
                        }
                    };
                    let cached = load_cache::<RepoCounts>(&cache, max_age).or_else(|| {
                        match fetch_counts(&repo) {
                            Ok(c) => Some(store_cache(&cache, c)),
                            Err(e) => {
                                info.error = Some(e);
                                None
                            }
                        }
                    });
                    if let Some(c) = cached {
                        info.fetched_at = Some(agent::format_utc(c.fetched_at));
                        info.counts = Some(c.data);
                    }
                    info
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect::<Vec<_>>()
    });
    Ok(infos)
}

pub fn format_repos(infos: &[RepoInfo]) -> String {
    let mut out = String::new();
    if infos.is_empty() {
        out.push_str(
            "ghvisualize monitors no repositories yet (add them in the app with File → Add \
             repository).\nConfigurations looked at:\n",
        );
        for p in config::known_config_paths() {
            let _ = writeln!(out, "  {}", p.display());
        }
        return out;
    }
    for i in infos {
        let _ = writeln!(out, "{} ({})  {}", i.repo, i.host, i.path);
        if let Some(c) = &i.counts {
            let partial = if c.complete { "" } else { " (partial)" };
            let fetched = i
                .fetched_at
                .as_deref()
                .and_then(parse_utc_timestamp)
                .map(ago)
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "    {} open PRs{partial}: {} by others, {} mine, {} by bots; {} request your \
                 review · {} open issues · fetched {fetched}",
                c.open_prs, c.others, c.mine, c.bots, c.review_requested, c.open_issues
            );
        }
        if let Some(e) = &i.error {
            let _ = writeln!(out, "    error: {e}");
        }
    }
    out
}

/// A pull request as `prs` reports it.
#[derive(Serialize, Deserialize, Clone)]
pub struct PrInfo {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    /// "mine", "other" or "bot".
    pub author_kind: String,
    pub draft: bool,
    /// APPROVED, CHANGES_REQUESTED, REVIEW_REQUIRED, or absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<String>,
    /// The signed-in user is asked to review it (directly or via a team).
    pub review_requested_from_you: bool,
    pub requested_reviewers: Vec<String>,
    /// Combined CI state: SUCCESS, FAILURE, PENDING, ERROR, EXPECTED.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<String>,
    /// MERGEABLE, CONFLICTING or UNKNOWN.
    pub mergeable: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_commit: String,
    /// The open pull request whose branch this one is based on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stacked_on: Option<u64>,
    pub labels: Vec<String>,
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
    pub created_at: String,
    pub updated_at: String,
    /// There is a ghvisualize-agent draft for it (filled in when listing).
    #[serde(default)]
    pub has_review_draft: bool,
}

fn pr_infos(list: &PullRequestList, requested: &[u64]) -> Vec<PrInfo> {
    let stacks = stack::compute(&list.prs);
    list.prs
        .iter()
        .zip(&stacks)
        .map(|(p, s)| PrInfo {
            number: p.number,
            title: p.title.clone(),
            url: p.url.clone(),
            author: p.author.clone(),
            author_kind: match p.author_kind {
                AuthorKind::Viewer => "mine",
                AuthorKind::Other => "other",
                AuthorKind::Bot => "bot",
            }
            .to_string(),
            draft: p.is_draft,
            review_decision: p.review_decision.clone(),
            review_requested_from_you: requested.contains(&p.number),
            requested_reviewers: p.requested_reviewers.clone(),
            checks: p.checks.clone(),
            mergeable: p.mergeable.clone(),
            head_ref: p.head_ref.clone(),
            base_ref: p.base_ref.clone(),
            head_commit: p.head_oid.clone(),
            stacked_on: s.parent.map(|i| list.prs[i].number),
            labels: p.labels.iter().map(|(n, _)| n.clone()).collect(),
            additions: p.additions,
            deletions: p.deletions,
            changed_files: p.changed_files,
            created_at: p.created_at.clone(),
            updated_at: p.updated_at.clone(),
            has_review_draft: false,
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
pub struct PrListing {
    pub repo: String,
    pub host: String,
    pub path: String,
    /// The signed-in user on this host.
    pub viewer: String,
    pub fetched_at: String,
    pub prs: Vec<PrInfo>,
}

/// The open pull requests of a repository, from the cache when it is at most
/// `max_age` seconds old. Progress goes to standard error.
pub fn prs(repo: &RepoEntry, max_age: i64) -> Result<PrListing> {
    let cache = agent::cache_path(repo, "prs.json")?;
    let cached = match load_cache::<(String, Vec<PrInfo>)>(&cache, max_age) {
        Some(c) => c,
        None => {
            let name = format!("{}/{}", repo.owner, repo.name);
            eprintln!("Fetching the open pull requests of {name}…");
            let list = backend::fetch_pull_requests_paged(repo, |l| {
                eprintln!("  {} so far", l.prs.len());
            })
            .with_context(|| format!("fetching the pull requests of {name}"))?;
            // Without it the list is still useful; the flag is just false.
            let requested = backend::fetch_review_requested(repo).unwrap_or_else(|e| {
                eprintln!("warning: could not find review requests: {e:#}");
                Vec::new()
            });
            store_cache(&cache, (list.viewer.clone(), pr_infos(&list, &requested)))
        }
    };
    let (viewer, mut prs) = cached.data;
    for p in &mut prs {
        p.has_review_draft = agent::draft_path(repo, p.number)
            .map(|d| d.exists())
            .unwrap_or(false);
    }
    Ok(PrListing {
        repo: format!("{}/{}", repo.owner, repo.name),
        host: repo.host.clone(),
        path: repo.path.clone(),
        viewer,
        fetched_at: agent::format_utc(cached.fetched_at),
        prs,
    })
}

/// Which pull requests `prs` lists.
pub struct PrFilter {
    /// "all", "others", "mine" or "bots".
    pub author: String,
    pub review_requested: bool,
    pub drafts: bool,
    pub limit: Option<usize>,
}

impl PrFilter {
    pub fn apply(&self, prs: &mut Vec<PrInfo>) {
        prs.retain(|p| {
            let author = match self.author.as_str() {
                "others" => p.author_kind == "other",
                "mine" => p.author_kind == "mine",
                "bots" => p.author_kind == "bot",
                _ => true,
            };
            author
                && (!self.review_requested || p.review_requested_from_you)
                && (self.drafts || !p.draft)
        });
        if let Some(n) = self.limit {
            prs.truncate(n);
        }
    }
}

pub fn format_prs(l: &PrListing, total: usize) -> String {
    let mut out = String::new();
    let fetched = parse_utc_timestamp(&l.fetched_at)
        .map(ago)
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "{} ({}): {} of {total} open pull requests, fetched {fetched}{}",
        l.repo,
        l.host,
        l.prs.len(),
        if l.viewer.is_empty() {
            String::new()
        } else {
            format!(", you are {}", l.viewer)
        }
    );
    for p in &l.prs {
        let mut tags = Vec::new();
        if p.draft {
            tags.push("draft".to_string());
        }
        match p.review_decision.as_deref() {
            Some("APPROVED") => tags.push("approved".into()),
            Some("CHANGES_REQUESTED") => tags.push("changes requested".into()),
            Some("REVIEW_REQUIRED") => tags.push("review required".into()),
            _ => {}
        }
        if p.review_requested_from_you {
            tags.push("REVIEW REQUESTED FROM YOU".into());
        }
        if let Some(c) = &p.checks {
            tags.push(format!("checks {}", c.to_lowercase()));
        }
        if p.mergeable == "CONFLICTING" {
            tags.push("conflicts".into());
        }
        if let Some(n) = p.stacked_on {
            tags.push(format!("stacked on #{n}"));
        }
        if p.has_review_draft {
            tags.push("has agent draft".into());
        }
        let updated = parse_utc_timestamp(&p.updated_at)
            .map(ago)
            .unwrap_or_default();
        let _ = writeln!(out, "#{}  {}", p.number, p.title);
        let _ = writeln!(
            out,
            "      by {} ({}) · {} ← {} · +{} -{} in {} files · updated {updated}{}",
            p.author,
            p.author_kind,
            p.base_ref,
            p.head_ref,
            p.additions,
            p.deletions,
            p.changed_files,
            if tags.is_empty() {
                String::new()
            } else {
                format!(" · {}", tags.join(" · "))
            }
        );
    }
    out
}

/// Find a monitored repository by "owner/name" or "host/owner/name".
pub fn find_known(name: &str) -> Result<RepoEntry> {
    let known = config::known_repos();
    let want = name.trim().trim_end_matches(".git").to_lowercase();
    let matches: Vec<&RepoEntry> = known
        .iter()
        .map(|(r, _)| r)
        .filter(|r| {
            let short = format!("{}/{}", r.owner, r.name).to_lowercase();
            let long = format!("{}/{short}", r.host.to_lowercase());
            want == short || want == long
        })
        .collect();
    match matches.as_slice() {
        [one] => backend::resolve_clone(Path::new(&one.path))
            .with_context(|| format!("the clone of {name} at {}", one.path)),
        [] => {
            let names: Vec<String> = known
                .iter()
                .map(|(r, _)| format!("{}/{}", r.owner, r.name))
                .collect();
            if names.is_empty() {
                anyhow::bail!(
                    "ghvisualize monitors no repositories (see `ghvisualize-agent repos`)"
                )
            }
            anyhow::bail!(
                "ghvisualize does not monitor {name}; it monitors {} (see `ghvisualize-agent repos`)",
                names.join(", ")
            )
        }
        _ => anyhow::bail!(
            "{name} matches several clones ({}); use host/owner/name or -C <clone>",
            matches
                .iter()
                .map(|r| r.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}
