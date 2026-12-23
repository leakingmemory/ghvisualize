// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Data collection through the `gh` and `git` command line tools.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::merge::{AutoMerge, MergeMethod, MergeOp, MergeSettings};
use crate::model::*;

/// Run a command and return stdout, or an error containing stderr.
fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("failed to spawn {:?}", cmd.get_program()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        bail!("{}", first.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Like [`run`], writing `input` to the command's standard input.
fn run_with_input(cmd: &mut Command, input: &[u8]) -> Result<String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn {:?}", cmd.get_program()))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).context("writing to the command")?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        bail!("{}", first.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// True when running inside a Flatpak sandbox.
fn in_flatpak() -> bool {
    static IN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IN.get_or_init(|| Path::new("/.flatpak-info").exists())
}

/// Build a command for a host tool. Inside Flatpak the runtime has neither
/// `gh` nor `git` (nor the user's gh credentials), so run the host's copies
/// through `flatpak-spawn --host`. Environment variables must be passed as
/// `--env=` arguments there, since the spawned process does not inherit ours.
fn host_cmd(program: &str, env: &[(&str, &str)]) -> Command {
    if in_flatpak() {
        let mut c = Command::new("flatpak-spawn");
        c.arg("--host");
        for (k, v) in env {
            c.arg(format!("--env={k}={v}"));
        }
        c.arg(program);
        c
    } else {
        let mut c = Command::new(program);
        c.envs(env.iter().copied());
        // The release build is a GUI-subsystem program without a console, so
        // each console child would otherwise flash up its own window.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c
    }
}

fn gh(host: &str) -> Command {
    // GH_HOST makes `gh` pick the right enterprise credentials.
    host_cmd("gh", &[("GH_HOST", host)])
}

fn git() -> Command {
    host_cmd("git", &[])
}

/// True when running as a strictly confined snap.
fn in_snap() -> bool {
    std::env::var_os("SNAP").is_some()
}

/// The `-c` options for git commands that talk to `host`. The snap cannot
/// read the user's ssh keys or git configuration, so there git fetches over
/// HTTPS, rewriting ssh remotes for `host`, with gh's login as credentials.
fn remote_config(host: &str) -> Vec<String> {
    if !in_snap() {
        return Vec::new();
    }
    let https = format!("url.https://{host}/.insteadOf");
    [
        "credential.helper=!gh auth git-credential".to_string(),
        format!("{https}=git@{host}:"),
        format!("{https}=ssh://git@{host}/"),
    ]
    .into_iter()
    .flat_map(|c| ["-c".to_string(), c])
    .collect()
}

fn gh_json(host: &str, args: &[&str]) -> Result<Value> {
    let mut c = gh(host);
    c.args(args);
    let out = run(&mut c)?;
    serde_json::from_str(&out).context("invalid JSON from gh")
}

/// Parse a git remote URL (ssh/https/scp-like) into (host, owner, name).
pub fn parse_remote_url(url: &str) -> Option<(String, String, String)> {
    let url = url.trim();
    let rest = if let Some(i) = url.find("://") {
        // scheme://[user@]host[:port]/owner/name(.git)
        let after = &url[i + 3..];
        let after = after.split_once('@').map(|(_, r)| r).unwrap_or(after);
        let (hostport, path) = after.split_once('/')?;
        let host = hostport.split(':').next()?;
        format!("{host}/{path}")
    } else if let Some((left, path)) = url.split_once(':') {
        // scp-like: git@host:owner/name.git
        let host = left.rsplit('@').next()?;
        format!("{host}/{path}")
    } else {
        return None;
    };
    let mut parts = rest.trim_end_matches('/').split('/');
    let host = parts.next()?.to_string();
    let owner = parts.next()?.to_string();
    let name = parts.next()?.trim_end_matches(".git").to_string();
    if host.is_empty() || owner.is_empty() || name.is_empty() {
        return None;
    }
    Some((host, owner, name))
}

/// Resolve a directory inside a local clone into a repo entry, using the
/// `origin` remote (or the first remote if there is no `origin`).
pub fn resolve_clone(dir: &Path) -> Result<RepoEntry> {
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let git = |args: &[&str]| run(git().arg("-C").arg(dir).args(args));
    let top = git(&["rev-parse", "--show-toplevel"]).context("not a git repository")?;
    let remote_url = git(&["remote", "get-url", "origin"]).or_else(|_| -> Result<String> {
        let remotes = git(&["remote"])?;
        let first = remotes
            .lines()
            .next()
            .ok_or_else(|| anyhow!("repository has no remotes"))?;
        git(&["remote", "get-url", first])
    })?;
    let (host, owner, name) = parse_remote_url(&remote_url)
        .ok_or_else(|| anyhow!("cannot parse remote URL {}", remote_url.trim()))?;
    Ok(RepoEntry {
        path: top.trim().to_string(),
        host,
        owner,
        name,
    })
}

/// Counts, plus the first page of open pull requests for the breakdown by
/// author and review state. `$q` searches for pull requests in the
/// repository that request a review from the viewer.
const SUMMARY_QUERY: &str = r#"
query($owner: String!, $name: String!, $q: String!) {
  viewer { login }
  forViewer: search(query: $q, type: ISSUE, first: 0) { issueCount }
  repository(owner: $owner, name: $name) {
    issues(states: OPEN) { totalCount }
    unassigned: issues(states: OPEN, filterBy: {assignee: null}) { totalCount }
    pullRequests(states: OPEN, first: 100) {
      totalCount
      pageInfo { hasNextPage endCursor }
      nodes { isDraft reviewDecision author { __typename login } }
    }
  }
}"#;

/// The further pages of open pull requests for the summary.
const SUMMARY_PRS_QUERY: &str = r#"
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: OPEN, first: 100, after: $cursor) {
      pageInfo { hasNextPage endCursor }
      nodes { isDraft reviewDecision author { __typename login } }
    }
  }
}"#;

const DEPENDABOT_QUERY: &str = r#"
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    vulnerabilityAlerts(states: OPEN, first: 100, after: $cursor) {
      pageInfo { hasNextPage endCursor }
      nodes { securityVulnerability { severity } }
    }
  }
}"#;

const PULL_REQUESTS_QUERY: &str = r#"
query($owner: String!, $name: String!, $cursor: String) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed autoMergeAllowed
    viewerPermission viewerDefaultMergeMethod
    pullRequests(states: OPEN, first: PAGE_SIZE, after: $cursor,
                 orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        id number title url isDraft reviewDecision mergeable
        mergeStateStatus viewerCanUpdateBranch
        autoMergeRequest { mergeMethod enabledBy { login } }
        author { __typename login }
        headRefName baseRefName headRefOid baseRefOid isCrossRepository
        createdAt updatedAt
        additions deletions changedFiles
        comments { totalCount }
        labels(first: 10) { nodes { name color } }
        reviewRequests(first: 10) {
          nodes { requestedReviewer {
            ... on User { login }
            ... on Team { name }
            ... on Bot { login }
            ... on Mannequin { login }
          } }
        }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
      }
    }
  }
}"#;

const REVIEW_THREADS_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 50, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id viewerCanResolve viewerCanUnresolve viewerCanReply
          path line startLine diffSide subjectType isResolved isOutdated
          comments(first: 100) {
            nodes {
              id author { login } body createdAt url
              viewerCanDelete viewerCanMinimize isMinimized minimizedReason
            }
          }
        }
      }
    }
  }
}"#;

/// What the paired phones get beyond the window's counts, in one light
/// query: the [`DETAIL_PRS`] most recently updated open pull requests (no
/// diff statistics, labels or reviewers) and the default branch's last
/// [`DETAIL_COMMITS`] commits, each with its combined CI state.
const DETAILS_QUERY: &str = r#"
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    defaultBranchRef {
      name
      target {
        ... on Commit {
          history(first: 5) {
            nodes {
              oid messageHeadline committedDate
              author { name user { login } }
              statusCheckRollup { state }
            }
          }
        }
      }
    }
    pullRequests(states: OPEN, first: 20, orderBy: {field: UPDATED_AT, direction: DESC}) {
      totalCount
      nodes {
        number title url isDraft reviewDecision mergeable updatedAt headRefName
        author { __typename login }
        commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
      }
    }
  }
}"#;

/// Open pull requests per repository in [`fetch_details`] (as in its query).
pub const DETAIL_PRS: usize = 20;
/// Default-branch commits per repository in [`fetch_details`].
pub const DETAIL_COMMITS: usize = 5;

/// Upper bound on how many open PRs the dialog loads.
const MAX_PULL_REQUESTS: usize = 1000;
/// PRs per GraphQL page. The query is heavy (labels, reviewers, CI status):
/// 50 per page takes ~6 s on busy repositories and sometimes runs into
/// GitHub's timeout (HTTP 502); 25 takes about half that.
const PR_PAGE_SIZE: usize = 25;

fn graphql(repo: &RepoEntry, query: &str, cursor: Option<&str>) -> Result<Value> {
    let mut vars = vec![("owner", repo.owner.as_str()), ("name", repo.name.as_str())];
    if let Some(cur) = cursor {
        vars.push(("cursor", cur));
    }
    graphql_vars(&repo.host, query, &vars)
}

/// Open issue and pull request counts of a repository, with the pull
/// requests split by author. Blocking; call from a worker thread.
pub fn fetch_issues_and_prs(repo: &RepoEntry) -> (Section<IssueSummary>, Section<PrSummary>) {
    let q = format!(
        "repo:{}/{} is:pr is:open review-requested:@me",
        repo.owner, repo.name
    );
    let vars = [
        ("owner", repo.owner.as_str()),
        ("name", repo.name.as_str()),
        ("q", q.as_str()),
    ];
    let v = match graphql_vars(&repo.host, SUMMARY_QUERY, &vars) {
        Ok(v) => v,
        Err(e) => {
            let e = e.to_string();
            return (Err(e.clone()), Err(e));
        }
    };
    let r = &v["data"]["repository"];
    let count = |x: &Value| x["totalCount"].as_u64().unwrap_or(0) as u32;
    let issues = IssueSummary {
        open: count(&r["issues"]),
        unassigned: count(&r["unassigned"]),
    };
    let viewer = v["data"]["viewer"]["login"].as_str().unwrap_or("");
    let mut prs = PrSummary {
        open: count(&r["pullRequests"]),
        for_viewer: v["data"]["forViewer"]["issueCount"].as_u64().unwrap_or(0) as u32,
        complete: true,
        ..Default::default()
    };
    let mut page = r["pullRequests"].clone();
    loop {
        add_to_summary(&mut prs, &page, viewer);
        let info = &page["pageInfo"];
        let Some(cursor) = info["endCursor"]
            .as_str()
            .filter(|_| info["hasNextPage"].as_bool() == Some(true))
        else {
            break;
        };
        match graphql(repo, SUMMARY_PRS_QUERY, Some(cursor)) {
            Ok(v) => page = v["data"]["repository"]["pullRequests"].clone(),
            // Keep the counts so far rather than losing the whole column.
            Err(_) => {
                prs.complete = false;
                break;
            }
        }
    }
    (Ok(issues), Ok(prs))
}

const REVIEW_REQUESTED_QUERY: &str = r#"
query($q: String!, $cursor: String) {
  search(query: $q, type: ISSUE, first: 100, after: $cursor) {
    pageInfo { hasNextPage endCursor }
    nodes { ... on PullRequest { number } }
  }
}"#;

/// Numbers of the open pull requests that request a review from the
/// signed-in user, directly or through a team.
pub fn fetch_review_requested(repo: &RepoEntry) -> Result<Vec<u64>> {
    let q = format!(
        "repo:{}/{} is:pr is:open review-requested:@me",
        repo.owner, repo.name
    );
    let mut numbers = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut vars = vec![("q", q.as_str())];
        if let Some(c) = &cursor {
            vars.push(("cursor", c.as_str()));
        }
        let v = graphql_vars(&repo.host, REVIEW_REQUESTED_QUERY, &vars)?;
        let s = &v["data"]["search"];
        numbers.extend(
            s["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n["number"].as_u64()),
        );
        match s["pageInfo"]["endCursor"].as_str() {
            Some(c) if s["pageInfo"]["hasNextPage"].as_bool() == Some(true) => {
                cursor = Some(c.to_string())
            }
            _ => return Ok(numbers),
        }
    }
}

/// Who opened a pull request, from its `author { __typename login }`.
pub fn author_kind(author: &Value, viewer: &str) -> AuthorKind {
    let login = author["login"].as_str().unwrap_or("");
    if author["__typename"].as_str() == Some("Bot") || login.ends_with("[bot]") {
        AuthorKind::Bot
    } else if !viewer.is_empty() && login.eq_ignore_ascii_case(viewer) {
        AuthorKind::Viewer
    } else {
        AuthorKind::Other
    }
}

fn add_to_summary(prs: &mut PrSummary, page: &Value, viewer: &str) {
    for n in page["nodes"].as_array().into_iter().flatten() {
        let kind = author_kind(&n["author"], viewer);
        match kind {
            AuthorKind::Viewer => prs.mine += 1,
            AuthorKind::Other => prs.others += 1,
            AuthorKind::Bot => prs.bots += 1,
        }
        if n["isDraft"].as_bool().unwrap_or(false) {
            prs.draft += 1;
            continue;
        }
        match n["reviewDecision"].as_str() {
            Some("APPROVED") => prs.approved += 1,
            Some("CHANGES_REQUESTED") => prs.changes_requested += 1,
            Some("REVIEW_REQUIRED") => {
                prs.review_required += 1;
                if kind == AuthorKind::Other {
                    prs.others_review_required += 1;
                }
            }
            _ => {}
        }
    }
}

/// Fetch the open pull requests of a repository, most recently updated first.
/// Blocking; call from a worker thread.
#[cfg(test)]
pub fn fetch_pull_requests(repo: &RepoEntry) -> Result<Vec<PullRequest>> {
    fetch_pull_requests_paged(repo, |_| {}).map(|l| l.prs)
}

/// Like [`fetch_pull_requests`], calling `on_page` with everything loaded so
/// far after each page except the last, so a UI can show partial results.
pub fn fetch_pull_requests_paged(
    repo: &RepoEntry,
    mut on_page: impl FnMut(&PullRequestList),
) -> Result<PullRequestList> {
    let mut list = PullRequestList::default();
    let mut cursor: Option<String> = None;
    let mut page_size = PR_PAGE_SIZE;
    let mut retries = 0;
    loop {
        let query = PULL_REQUESTS_QUERY.replace("PAGE_SIZE", &page_size.to_string());
        let v = match graphql(repo, &query, cursor.as_deref()) {
            Ok(v) => v,
            // GitHub gives up on slow GraphQL queries with 502/504: retry the
            // same page with fewer PRs.
            Err(e) if is_timeout(&e.to_string()) && retries < 3 => {
                retries += 1;
                page_size = (page_size / 2).max(5);
                continue;
            }
            Err(e) => return Err(e),
        };
        retries = 0;
        let r = &v["data"]["repository"];
        let conn = &r["pullRequests"];
        if conn.is_null() {
            bail!("repository not found or not accessible");
        }
        list.merge = parse_merge_settings(r);
        list.viewer = v["data"]["viewer"]["login"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        list.prs
            .extend(parse_pull_requests(&conn["nodes"], &list.viewer));
        let page = &conn["pageInfo"];
        if page["hasNextPage"].as_bool() == Some(true) && list.prs.len() < MAX_PULL_REQUESTS {
            cursor = page["endCursor"].as_str().map(String::from);
            on_page(&list);
        } else {
            return Ok(list);
        }
    }
}

fn is_timeout(err: &str) -> bool {
    ["HTTP 502", "HTTP 503", "HTTP 504", "timed out", "timeout"]
        .iter()
        .any(|m| err.contains(m))
}

/// The review comment threads of a pull request. Blocking.
pub fn fetch_review_threads(repo: &RepoEntry, number: u64) -> Result<Vec<ReviewThread>> {
    let mut threads = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let q = format!("query={REVIEW_THREADS_QUERY}");
        let (o, n) = (
            format!("owner={}", repo.owner),
            format!("name={}", repo.name),
        );
        let num = format!("number={number}");
        let mut args = vec![
            "api",
            "graphql",
            "--hostname",
            &repo.host,
            "-f",
            &q,
            "-f",
            &o,
            "-f",
            &n,
            // -F: the number is an Int.
            "-F",
            &num,
        ];
        let c;
        if let Some(cur) = &cursor {
            c = format!("cursor={cur}");
            args.extend(["-f", &c]);
        }
        let v = gh_json(&repo.host, &args)?;
        if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
            bail!("{}", errs[0]["message"].as_str().unwrap_or("GraphQL error"));
        }
        let conn = &v["data"]["repository"]["pullRequest"]["reviewThreads"];
        threads.extend(parse_review_threads(&conn["nodes"]));
        if conn["pageInfo"]["hasNextPage"].as_bool() == Some(true) {
            cursor = conn["pageInfo"]["endCursor"].as_str().map(String::from);
        } else {
            return Ok(threads);
        }
    }
}

fn parse_review_threads(nodes: &Value) -> Vec<ReviewThread> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let line = |v: &Value| v.as_u64().map(|n| n as u32);
    nodes
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| ReviewThread {
            id: s(&t["id"]),
            can_resolve: t["viewerCanResolve"].as_bool().unwrap_or(false),
            can_unresolve: t["viewerCanUnresolve"].as_bool().unwrap_or(false),
            can_reply: t["viewerCanReply"].as_bool().unwrap_or(false),
            path: s(&t["path"]),
            line: line(&t["line"]),
            start_line: line(&t["startLine"]),
            left_side: t["diffSide"].as_str() == Some("LEFT"),
            file_level: t["subjectType"].as_str() == Some("FILE"),
            is_resolved: t["isResolved"].as_bool().unwrap_or(false),
            is_outdated: t["isOutdated"].as_bool().unwrap_or(false),
            comments: t["comments"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| ReviewComment {
                    id: s(&c["id"]),
                    author: c["author"]["login"].as_str().unwrap_or("ghost").to_string(),
                    body: s(&c["body"]),
                    created_at: s(&c["createdAt"]),
                    url: s(&c["url"]),
                    can_delete: c["viewerCanDelete"].as_bool().unwrap_or(false),
                    can_minimize: c["viewerCanMinimize"].as_bool().unwrap_or(false),
                    is_minimized: c["isMinimized"].as_bool().unwrap_or(false),
                    minimized_reason: c["minimizedReason"]
                        .as_str()
                        .map(|r| r.to_lowercase().replace('_', " ")),
                })
                .collect(),
            agent: None,
        })
        .collect()
}

const REVIEWS_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviews(last: 100) {
        nodes { id state author { login } body submittedAt url }
      }
    }
  }
}"#;

/// The submitted reviews of a pull request (the last 100), oldest first.
pub fn fetch_reviews(repo: &RepoEntry, number: u64) -> Result<Vec<Review>> {
    let q = format!("query={REVIEWS_QUERY}");
    let (o, n) = (
        format!("owner={}", repo.owner),
        format!("name={}", repo.name),
    );
    let num = format!("number={number}");
    let args = [
        "api",
        "graphql",
        "--hostname",
        &repo.host,
        "-f",
        &q,
        "-f",
        &o,
        "-f",
        &n,
        "-F",
        &num,
    ];
    let v = gh_json(&repo.host, &args)?;
    if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
        bail!("{}", errs[0]["message"].as_str().unwrap_or("GraphQL error"));
    }
    Ok(parse_reviews(
        &v["data"]["repository"]["pullRequest"]["reviews"]["nodes"],
    ))
}

fn parse_reviews(nodes: &Value) -> Vec<Review> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    nodes
        .as_array()
        .into_iter()
        .flatten()
        // Pending reviews have no submission time and are only the viewer's.
        .filter(|r| r["state"].as_str() != Some("PENDING"))
        .map(|r| Review {
            id: s(&r["id"]),
            state: s(&r["state"]),
            author: r["author"]["login"].as_str().unwrap_or("ghost").to_string(),
            body: s(&r["body"]),
            submitted_at: s(&r["submittedAt"]),
            url: s(&r["url"]),
        })
        .collect()
}

const REVIEW_STATE_QUERY: &str = r#"
query($owner: String!, $name: String!, $number: Int!) {
  viewer { login }
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      state
      reviews(last: 50) { nodes { author { login } state submittedAt url } }
    }
  }
}"#;

/// Whether a pull request is still open, and the reviews the signed-in user
/// submitted on it.
#[derive(Debug, Clone, Default)]
pub struct ReviewState {
    /// OPEN, CLOSED or MERGED.
    pub state: String,
    /// The viewer's submitted reviews: (submitted at, state, URL).
    pub viewer_reviews: Vec<(String, String, String)>,
}

pub fn fetch_review_state(repo: &RepoEntry, number: u64) -> Result<ReviewState> {
    let q = format!("query={REVIEW_STATE_QUERY}");
    let (o, n) = (
        format!("owner={}", repo.owner),
        format!("name={}", repo.name),
    );
    let num = format!("number={number}");
    let args = [
        "api",
        "graphql",
        "--hostname",
        &repo.host,
        "-f",
        &q,
        "-f",
        &o,
        "-f",
        &n,
        "-F",
        &num,
    ];
    let v = gh_json(&repo.host, &args)?;
    if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
        bail!("{}", errs[0]["message"].as_str().unwrap_or("GraphQL error"));
    }
    Ok(parse_review_state(&v))
}

fn parse_review_state(v: &Value) -> ReviewState {
    let viewer = v["data"]["viewer"]["login"].as_str().unwrap_or("");
    let pr = &v["data"]["repository"]["pullRequest"];
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    ReviewState {
        state: s(&pr["state"]),
        viewer_reviews: pr["reviews"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| {
                !viewer.is_empty()
                    && r["author"]["login"].as_str() == Some(viewer)
                    && r["state"].as_str() != Some("PENDING")
            })
            .map(|r| (s(&r["submittedAt"]), s(&r["state"]), s(&r["url"])))
            .collect(),
    }
}

/// Something to do about a review thread, comment or review on GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadOp {
    /// Resolve a thread, first replying with the reason when there is one.
    Resolve {
        thread_id: String,
        reason: Option<String>,
    },
    Unresolve {
        thread_id: String,
    },
    /// Delete a comment (the viewer's own, or as a maintainer).
    DeleteComment {
        comment_id: String,
    },
    /// Hide a comment; the classifier is SPAM, ABUSE, OFF_TOPIC, OUTDATED,
    /// DUPLICATE or RESOLVED.
    Hide {
        comment_id: String,
        classifier: &'static str,
    },
    Unhide {
        comment_id: String,
    },
    /// Dismiss an approving or changes-requested review.
    DismissReview {
        review_id: String,
        message: String,
    },
}

/// The message GitHub requires when a review is dismissed without a reason.
pub const DEFAULT_DISMISS_MESSAGE: &str = "Dismissed.";

/// Carry out a [`ThreadOp`]. Returns a short description of what was done.
pub fn run_thread_op(repo: &RepoEntry, op: &ThreadOp) -> Result<String> {
    let host = repo.host.as_str();
    match op {
        ThreadOp::Resolve { thread_id, reason } => {
            if let Some(reason) = reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                graphql_vars(
                    host,
                    "mutation($id: ID!, $body: String!) {
                       addPullRequestReviewThreadReply(input: {pullRequestReviewThreadId: $id, body: $body}) {
                         comment { id } } }",
                    &[("id", thread_id), ("body", reason)],
                )
                .context("replying with the reason")?;
            }
            graphql_vars(
                host,
                "mutation($id: ID!) { resolveReviewThread(input: {threadId: $id}) { thread { isResolved } } }",
                &[("id", thread_id)],
            )?;
            Ok(if reason.as_deref().is_some_and(|r| !r.trim().is_empty()) {
                "Replied and resolved the conversation.".into()
            } else {
                "Resolved the conversation.".into()
            })
        }
        ThreadOp::Unresolve { thread_id } => {
            graphql_vars(
                host,
                "mutation($id: ID!) { unresolveReviewThread(input: {threadId: $id}) { thread { isResolved } } }",
                &[("id", thread_id)],
            )?;
            Ok("Reopened the conversation.".into())
        }
        ThreadOp::DeleteComment { comment_id } => {
            graphql_vars(
                host,
                "mutation($id: ID!) { deletePullRequestReviewComment(input: {id: $id}) { clientMutationId } }",
                &[("id", comment_id)],
            )?;
            Ok("Deleted the comment.".into())
        }
        ThreadOp::Hide {
            comment_id,
            classifier,
        } => {
            graphql_vars(
                host,
                "mutation($id: ID!, $c: ReportedContentClassifiers!) {
                   minimizeComment(input: {subjectId: $id, classifier: $c}) { minimizedComment { isMinimized } } }",
                &[("id", comment_id), ("c", classifier)],
            )?;
            Ok(format!(
                "Hid the comment as {}.",
                classifier.to_lowercase().replace('_', " ")
            ))
        }
        ThreadOp::Unhide { comment_id } => {
            graphql_vars(
                host,
                "mutation($id: ID!) { unminimizeComment(input: {subjectId: $id}) { unminimizedComment { isMinimized } } }",
                &[("id", comment_id)],
            )?;
            Ok("Showed the comment again.".into())
        }
        ThreadOp::DismissReview { review_id, message } => {
            let message = match message.trim() {
                "" => DEFAULT_DISMISS_MESSAGE,
                m => m,
            };
            graphql_vars(
                host,
                "mutation($id: ID!, $m: String!) {
                   dismissPullRequestReview(input: {pullRequestReviewId: $id, message: $m}) {
                     pullRequestReview { state } } }",
                &[("id", review_id), ("m", message)],
            )?;
            Ok("Dismissed the review.".into())
        }
    }
}

/// The diff of a pull request, from GitHub or, when GitHub refuses it as too
/// large, computed in the local clone. The second value says where it came
/// from when that was not GitHub. Blocking; call from a worker thread.
pub fn pull_request_diff(repo: &RepoEntry, pr: &PullRequest) -> Result<(String, Option<String>)> {
    match fetch_pull_request_diff(repo, pr.number) {
        Ok(text) => Ok((text, None)),
        Err(e) if is_diff_refused(&e.to_string()) => {
            let text = local_diff(repo, pr, &pr.base_ref, &pr.base_oid).with_context(|| {
                format!("GitHub refused the diff ({e}), and diffing locally failed")
            })?;
            Ok((
                text,
                Some(format!(
                    "Computed locally in {}: GitHub refuses diffs this large.",
                    repo.path
                )),
            ))
        }
        Err(e) => Err(e),
    }
}

/// The combined diff of a stacked pull request and everything below it:
/// `base_oid...pr.head_oid`, where `base_ref`/`base_oid` is the branch the
/// bottom of the stack targets. Uses GitHub's compare API, and the local clone
/// when GitHub refuses the diff as too large. Blocking.
pub fn stack_diff(
    repo: &RepoEntry,
    pr: &PullRequest,
    base_ref: &str,
    base_oid: &str,
) -> Result<(String, Option<String>)> {
    if pr.head_oid.is_empty() || base_oid.is_empty() {
        bail!("the pull request's commits are unknown; refresh the list");
    }
    let path = format!(
        "repos/{}/{}/compare/{}...{}",
        repo.owner, repo.name, base_oid, pr.head_oid
    );
    let mut c = gh(&repo.host);
    c.args([
        "api",
        "--hostname",
        &repo.host,
        "-H",
        "Accept: application/vnd.github.diff",
        &path,
    ]);
    match run(&mut c) {
        Ok(text) => Ok((text, None)),
        Err(e) if is_diff_refused(&e.to_string()) => {
            let text = local_diff(repo, pr, base_ref, base_oid).with_context(|| {
                format!("GitHub refused the diff ({e}), and diffing locally failed")
            })?;
            Ok((
                text,
                Some(format!(
                    "Computed locally in {}: GitHub refuses diffs this large.",
                    repo.path
                )),
            ))
        }
        Err(e) => Err(e),
    }
}

/// GitHub answers 406 for diffs over its file/line limits ("the diff exceeded
/// the maximum number of files (300)", "... lines (20000)", "too large").
fn is_diff_refused(err: &str) -> bool {
    err.contains("HTTP 406") || err.contains("exceeded the maximum") || err.contains("too large")
}

/// The name of the clone's remote that points at this GitHub repository.
fn find_remote(repo: &RepoEntry) -> Result<String> {
    let remotes = run(git().args(["-C", &repo.path, "remote"]))?;
    for name in remotes.lines().map(str::trim).filter(|n| !n.is_empty()) {
        let url = run(git().args(["-C", &repo.path, "remote", "get-url", name]))?;
        if let Some((host, owner, repo_name)) = parse_remote_url(&url) {
            if host.eq_ignore_ascii_case(&repo.host)
                && owner.eq_ignore_ascii_case(&repo.owner)
                && repo_name.eq_ignore_ascii_case(&repo.name)
            {
                return Ok(name.to_string());
            }
        }
    }
    bail!(
        "no remote in {} points at {}",
        repo.path,
        repo.display_name()
    )
}

fn has_commit(path: &str, oid: &str) -> bool {
    run(git().args(["-C", path, "cat-file", "-e", &format!("{oid}^{{commit}}")])).is_ok()
}

/// `git diff base...head` of a pull request in the local clone, fetching the
/// PR head (GitHub's refs/pull/N/head) and base branch first if needed.
///
/// The fetch writes no refs and no FETCH_HEAD (`--refmap=` turns off the
/// opportunistic remote-tracking update); it only adds objects, which git's
/// normal gc can prune again.
/// `base_oid` is the tip of branch `base_ref` (the PR's own base, or for a
/// whole-stack diff the base of the bottom PR).
fn local_diff(
    repo: &RepoEntry,
    pr: &PullRequest,
    base_ref: &str,
    base_oid: &str,
) -> Result<String> {
    if pr.head_oid.is_empty() || base_oid.is_empty() {
        bail!("the pull request's commits are unknown; refresh the list");
    }
    let path = repo.path.as_str();
    if !(has_commit(path, &pr.head_oid) && has_commit(path, base_oid)) {
        let remote = find_remote(repo)?;
        let head_ref = format!("refs/pull/{}/head", pr.number);
        let base_ref = format!("refs/heads/{base_ref}");
        run(git().args(remote_config(&repo.host)).args([
            "-C",
            path,
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--refmap=",
            &remote,
            &head_ref,
            &base_ref,
        ]))
        .context("git fetch failed")?;
        if !(has_commit(path, &pr.head_oid) && has_commit(path, base_oid)) {
            bail!("the pull request changed on GitHub since the list was loaded; refresh it");
        }
    }
    // Fixed output format whatever the user's git config says.
    run(git().args([
        "-C",
        path,
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--find-renames",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        &format!("{}...{}", base_oid, pr.head_oid),
    ]))
}

/// Fetch the unified diff of a pull request (base...head, as GitHub shows it).
/// One pull request and its description, from the REST API.
pub fn fetch_pull_request(repo: &RepoEntry, number: u64) -> Result<(PullRequest, String)> {
    let path = format!("repos/{}/{}/pulls/{}", repo.owner, repo.name, number);
    let p = gh_json(&repo.host, &["api", "--hostname", &repo.host, &path])?;
    Ok(parse_rest_pull_request(&p))
}

fn parse_rest_pull_request(p: &Value) -> (PullRequest, String) {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let n = |v: &Value| v.as_u64().unwrap_or(0) as u32;
    let pr = PullRequest {
        number: p["number"].as_u64().unwrap_or(0),
        id: s(&p["node_id"]),
        title: s(&p["title"]),
        url: s(&p["html_url"]),
        author: p["user"]["login"].as_str().unwrap_or("ghost").to_string(),
        is_draft: p["draft"].as_bool().unwrap_or(false),
        head_ref: s(&p["head"]["ref"]),
        base_ref: s(&p["base"]["ref"]),
        head_oid: s(&p["head"]["sha"]),
        base_oid: s(&p["base"]["sha"]),
        is_cross_repository: p["head"]["repo"]["full_name"] != p["base"]["repo"]["full_name"],
        created_at: s(&p["created_at"]),
        updated_at: s(&p["updated_at"]),
        additions: n(&p["additions"]),
        deletions: n(&p["deletions"]),
        changed_files: n(&p["changed_files"]),
        ..PullRequest::default()
    };
    (pr, s(&p["body"]))
}

/// A review to post on a pull request.
#[derive(Debug, Clone)]
pub struct ReviewSubmission {
    pub number: u64,
    /// The commit the comments' line numbers refer to.
    pub commit: String,
    /// APPROVE, COMMENT or REQUEST_CHANGES.
    pub event: &'static str,
    pub body: String,
    pub comments: Vec<SubmitComment>,
}

#[derive(Debug, Clone)]
pub struct SubmitComment {
    pub path: String,
    pub line: u32,
    pub start_line: Option<u32>,
    /// RIGHT (new file) or LEFT (old file).
    pub side: &'static str,
    pub body: String,
}

fn review_payload(r: &ReviewSubmission) -> Value {
    let comments: Vec<Value> = r
        .comments
        .iter()
        .map(|c| {
            let mut v = serde_json::json!({
                "path": c.path,
                "line": c.line,
                "side": c.side,
                "body": c.body,
            });
            if let Some(start) = c.start_line.filter(|&s| s < c.line) {
                v["start_line"] = start.into();
                v["start_side"] = c.side.into();
            }
            v
        })
        .collect();
    let mut v = serde_json::json!({
        "commit_id": r.commit,
        "event": r.event,
        "comments": comments,
    });
    if !r.body.is_empty() {
        v["body"] = r.body.clone().into();
    }
    v
}

/// Post a review with its line comments in one go. Returns the review's URL.
pub fn submit_review(repo: &RepoEntry, r: &ReviewSubmission) -> Result<String> {
    let path = format!(
        "repos/{}/{}/pulls/{}/reviews",
        repo.owner, repo.name, r.number
    );
    let mut c = gh(&repo.host);
    c.args([
        "api",
        "--hostname",
        &repo.host,
        "--method",
        "POST",
        &path,
        "--input",
        "-",
    ]);
    let body = serde_json::to_vec(&review_payload(r))?;
    let out = run_with_input(&mut c, &body)?;
    let v: Value = serde_json::from_str(&out).unwrap_or_default();
    Ok(v["html_url"].as_str().unwrap_or_default().to_string())
}

pub fn fetch_pull_request_diff(repo: &RepoEntry, number: u64) -> Result<String> {
    let path = format!("repos/{}/{}/pulls/{}", repo.owner, repo.name, number);
    let mut c = gh(&repo.host);
    c.args([
        "api",
        "--hostname",
        &repo.host,
        "-H",
        "Accept: application/vnd.github.diff",
        &path,
    ]);
    run(&mut c)
}

fn parse_merge_settings(r: &Value) -> MergeSettings {
    let flag = |k: &str| r[k].as_bool().unwrap_or(false);
    MergeSettings {
        merge_allowed: flag("mergeCommitAllowed"),
        squash_allowed: flag("squashMergeAllowed"),
        rebase_allowed: flag("rebaseMergeAllowed"),
        auto_merge_allowed: flag("autoMergeAllowed"),
        viewer_permission: r["viewerPermission"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        default_method: r["viewerDefaultMergeMethod"]
            .as_str()
            .and_then(MergeMethod::from_graphql),
    }
}

/// Carry out a merge-related change on GitHub; returns a short description of
/// what happened. Every change names the head commit it was decided on, so
/// GitHub refuses it if the pull request changed in the meantime.
/// Blocking; call from a worker thread.
pub fn run_merge_op(repo: &RepoEntry, op: &MergeOp) -> Result<String> {
    let pulls = format!("repos/{}/{}/pulls", repo.owner, repo.name);
    match op {
        MergeOp::Merge {
            number,
            head_oid,
            method,
            title,
            body,
        } => {
            let path = format!("{pulls}/{number}/merge");
            let mut args = vec![
                "api".to_string(),
                "--hostname".into(),
                repo.host.clone(),
                "-X".into(),
                "PUT".into(),
                path,
                "-f".into(),
                format!("merge_method={}", method.rest_name()),
                "-f".into(),
                format!("sha={head_oid}"),
            ];
            if method.has_message() && !title.trim().is_empty() {
                args.extend(["-f".into(), format!("commit_title={}", title.trim())]);
            }
            if method.has_message() && !body.trim().is_empty() {
                args.extend(["-f".into(), format!("commit_message={}", body.trim())]);
            }
            let v = gh_json(
                &repo.host,
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
            )?;
            let sha = v["sha"].as_str().unwrap_or_default();
            Ok(format!(
                "Merged #{number} ({}){}",
                method.rest_name(),
                if sha.is_empty() {
                    String::new()
                } else {
                    format!(" as {}", &sha[..sha.len().min(10)])
                }
            ))
        }
        MergeOp::UpdateBranch { number, head_oid } => {
            let path = format!("{pulls}/{number}/update-branch");
            let expected = format!("expected_head_sha={head_oid}");
            gh_json(
                &repo.host,
                &[
                    "api",
                    "--hostname",
                    &repo.host,
                    "-X",
                    "PUT",
                    &path,
                    "-f",
                    &expected,
                ],
            )?;
            Ok(format!(
                "Updating #{number} with its base branch; GitHub does this in the background"
            ))
        }
        MergeOp::EnableAutoMerge {
            number,
            pr_id,
            head_oid,
            method,
            title,
            body,
        } => {
            let mut vars = vec![
                ("id", pr_id.as_str()),
                ("oid", head_oid.as_str()),
                ("method", method.graphql_name()),
            ];
            let (title, body) = (title.trim(), body.trim());
            if method.has_message() && !title.is_empty() {
                vars.push(("headline", title));
            }
            if method.has_message() && !body.is_empty() {
                vars.push(("body", body));
            }
            graphql_vars(
                &repo.host,
                r#"mutation($id: ID!, $oid: GitObjectID!, $method: PullRequestMergeMethod!,
                            $headline: String, $body: String) {
                  enablePullRequestAutoMerge(input: {pullRequestId: $id, expectedHeadOid: $oid,
                      mergeMethod: $method, commitHeadline: $headline, commitBody: $body}) {
                    pullRequest { number }
                  }
                }"#,
                &vars,
            )?;
            Ok(format!(
                "Auto-merge ({}) enabled for #{number}; GitHub merges it when it can",
                method.rest_name()
            ))
        }
        MergeOp::DisableAutoMerge { number, pr_id } => {
            graphql_vars(
                &repo.host,
                r#"mutation($id: ID!) {
                  disablePullRequestAutoMerge(input: {pullRequestId: $id}) {
                    pullRequest { number }
                  }
                }"#,
                &[("id", pr_id.as_str())],
            )?;
            Ok(format!("Auto-merge cancelled for #{number}"))
        }
    }
}

/// Run a GraphQL mutation with string variables (passed with -f, so values are
/// never reinterpreted as numbers or booleans).
/// Run a GraphQL query or mutation with string variables. They are passed
/// with -f, not -F: -F would turn names like "2048" or "true" into numbers or
/// booleans.
fn graphql_vars(host: &str, query: &str, vars: &[(&str, &str)]) -> Result<Value> {
    let q = format!("query={query}");
    let pairs: Vec<String> = vars.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mut args = vec!["api", "graphql", "--hostname", host, "-f", &q];
    for p in &pairs {
        args.extend(["-f", p.as_str()]);
    }
    let v = gh_json(host, &args)?;
    if let Some(errs) = v["errors"].as_array().filter(|e| !e.is_empty()) {
        bail!("{}", errs[0]["message"].as_str().unwrap_or("GraphQL error"));
    }
    Ok(v)
}

fn parse_pull_requests(nodes: &Value, viewer: &str) -> Vec<PullRequest> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let n = |v: &Value| v.as_u64().unwrap_or(0) as u32;
    nodes
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| PullRequest {
            number: p["number"].as_u64().unwrap_or(0),
            id: s(&p["id"]),
            merge_state_status: s(&p["mergeStateStatus"]),
            can_update_branch: p["viewerCanUpdateBranch"].as_bool().unwrap_or(false),
            auto_merge: p["autoMergeRequest"].as_object().map(|a| AutoMerge {
                method: a
                    .get("mergeMethod")
                    .and_then(Value::as_str)
                    .and_then(MergeMethod::from_graphql),
                enabled_by: a
                    .get("enabledBy")
                    .and_then(|b| b["login"].as_str())
                    .unwrap_or("someone")
                    .to_string(),
            }),
            title: s(&p["title"]),
            url: s(&p["url"]),
            // Deleted accounts come back as a null author.
            author: p["author"]["login"].as_str().unwrap_or("ghost").to_string(),
            author_kind: author_kind(&p["author"], viewer),
            is_draft: p["isDraft"].as_bool().unwrap_or(false),
            review_decision: p["reviewDecision"].as_str().map(String::from),
            mergeable: s(&p["mergeable"]),
            head_ref: s(&p["headRefName"]),
            head_oid: s(&p["headRefOid"]),
            base_oid: s(&p["baseRefOid"]),
            is_cross_repository: p["isCrossRepository"].as_bool().unwrap_or(false),
            base_ref: s(&p["baseRefName"]),
            created_at: s(&p["createdAt"]),
            updated_at: s(&p["updatedAt"]),
            additions: n(&p["additions"]),
            deletions: n(&p["deletions"]),
            changed_files: n(&p["changedFiles"]),
            comments: n(&p["comments"]["totalCount"]),
            labels: p["labels"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| (s(&l["name"]), s(&l["color"])))
                .collect(),
            requested_reviewers: p["reviewRequests"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    let r = &r["requestedReviewer"];
                    r["login"].as_str().or(r["name"].as_str()).map(String::from)
                })
                .collect(),
            checks: p["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"]
                .as_str()
                .map(String::from),
        })
        .collect()
}

/// The recent pull requests and default-branch commits the phones get.
/// Blocking; call from a worker thread.
pub fn fetch_details(repo: &RepoEntry) -> Section<RepoDetails> {
    let v = graphql(repo, DETAILS_QUERY, None).map_err(|e| e.to_string())?;
    parse_details(&v["data"]["repository"])
}

fn parse_details(r: &Value) -> Section<RepoDetails> {
    if r.is_null() {
        return Err("repository not found or not accessible".into());
    }
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let branch = &r["defaultBranchRef"];
    let commits = branch["target"]["history"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .take(DETAIL_COMMITS)
        .map(|c| RecentCommit {
            oid: s(&c["oid"]),
            headline: s(&c["messageHeadline"]),
            author: c["author"]["user"]["login"]
                .as_str()
                .or(c["author"]["name"].as_str())
                .unwrap_or_default()
                .to_string(),
            committed_at: s(&c["committedDate"]),
            checks: c["statusCheckRollup"]["state"].as_str().map(String::from),
        })
        .collect();
    let mut prs = parse_pull_requests(&r["pullRequests"]["nodes"], "");
    prs.truncate(DETAIL_PRS);
    Ok(RepoDetails {
        default_branch: s(&branch["name"]),
        open_prs: r["pullRequests"]["totalCount"].as_u64().unwrap_or(0) as u32,
        prs,
        commits,
    })
}

fn fetch_dependabot(repo: &RepoEntry) -> Section<SeverityCounts> {
    let mut counts = SeverityCounts::default();
    let mut cursor: Option<String> = None;
    loop {
        let v = graphql(repo, DEPENDABOT_QUERY, cursor.as_deref()).map_err(|e| e.to_string())?;
        let alerts = &v["data"]["repository"]["vulnerabilityAlerts"];
        if alerts.is_null() {
            return Err("not accessible".into());
        }
        for n in alerts["nodes"].as_array().into_iter().flatten() {
            counts.add(
                n["securityVulnerability"]["severity"]
                    .as_str()
                    .unwrap_or(""),
            );
        }
        let page = &alerts["pageInfo"];
        if page["hasNextPage"].as_bool() == Some(true) {
            cursor = page["endCursor"].as_str().map(String::from);
        } else {
            return Ok(counts);
        }
    }
}

/// Fetch all pages of a REST list endpoint.
///
/// Recent `gh` merges the pages of `--paginate` into one JSON array, older
/// releases (e.g. 2.45 in Ubuntu 24.04, used by the snap) print one array per
/// page back to back. `--slurp` only exists since 2.48, so instead parse the
/// output as a stream of arrays, which works for both.
fn rest_list(repo: &RepoEntry, endpoint: &str) -> Result<Vec<Value>> {
    let path = format!("repos/{}/{}/{}", repo.owner, repo.name, endpoint);
    let mut c = gh(&repo.host);
    c.args(["api", "--hostname", &repo.host, "--paginate", &path]);
    parse_pages(&run(&mut c)?)
}

fn parse_pages(out: &str) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for page in serde_json::Deserializer::from_str(out).into_iter::<Value>() {
        match page.context("invalid JSON from gh")? {
            Value::Array(a) => items.extend(a),
            other => bail!("unexpected response: {}", other),
        }
    }
    Ok(items)
}

/// Shorten typical "feature disabled / forbidden" errors from the REST API.
fn short_err(e: anyhow::Error) -> String {
    let s = e.to_string();
    if s.contains("HTTP 404") || s.contains("no analysis found") {
        "not enabled".into()
    } else if s.contains("HTTP 403") {
        "no access".into()
    } else {
        s
    }
}

fn fetch_code_scanning(repo: &RepoEntry) -> Section<SeverityCounts> {
    let alerts =
        rest_list(repo, "code-scanning/alerts?state=open&per_page=100").map_err(short_err)?;
    let mut counts = SeverityCounts::default();
    for a in alerts {
        let rule = &a["rule"];
        let sev = rule["security_severity_level"]
            .as_str()
            .or_else(|| rule["severity"].as_str())
            .unwrap_or("");
        counts.add(sev);
    }
    Ok(counts)
}

fn fetch_secret_scanning(repo: &RepoEntry) -> Section<u32> {
    rest_list(repo, "secret-scanning/alerts?state=open&per_page=100")
        .map(|v| v.len() as u32)
        .map_err(short_err)
}

fn fetch_local(path: &str) -> Section<LocalSummary> {
    let out = run(git().args(["-C", path, "status", "--porcelain=v2", "--branch"]))
        .map_err(|e| e.to_string())?;
    let mut s = LocalSummary {
        last_fetch: last_fetch(path),
        ..LocalSummary::default()
    };
    for line in out.lines() {
        if let Some(b) = line.strip_prefix("# branch.head ") {
            s.branch = b.to_string();
        } else if let Some(u) = line.strip_prefix("# branch.upstream ") {
            s.upstream = Some(u.to_string());
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            for tok in ab.split_whitespace() {
                if let Some(n) = tok.strip_prefix('+') {
                    s.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = tok.strip_prefix('-') {
                    s.behind = n.parse().unwrap_or(0);
                }
            }
        } else if !line.starts_with('#') && !line.is_empty() {
            s.dirty_files += 1;
        }
    }
    Ok(s)
}

/// When the clone last fetched: the time of its `FETCH_HEAD` (Unix seconds),
/// None if it never fetched or the file cannot be read.
fn last_fetch(path: &str) -> Option<u64> {
    let rel = run(git().args(["-C", path, "rev-parse", "--git-path", "FETCH_HEAD"])).ok()?;
    // Relative to the clone unless absolute (in a linked worktree).
    let file = Path::new(path).join(rel.trim());
    let modified = std::fs::metadata(file).ok()?.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// The files of a clone's working tree (tracked, plus untracked ones git does
/// not ignore), sorted, and the checked-out branch (or "HEAD" when detached).
pub fn list_files(path: &str) -> Result<(Vec<String>, String)> {
    let out = run(git().args([
        "-C",
        path,
        "-c",
        "core.quotePath=false",
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ]))?;
    let mut files: Vec<String> = out
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(String::from)
        .collect();
    files.sort();
    files.dedup();
    let branch = run(git().args(["-C", path, "rev-parse", "--abbrev-ref", "HEAD"]))
        .map(|b| b.trim().to_string())
        .unwrap_or_else(|_| "HEAD".into());
    Ok((files, branch))
}

/// Optionally `git fetch` the local clone so ahead/behind is up to date.
pub fn git_fetch(path: &str, host: &str) -> Result<()> {
    run(git()
        .args(remote_config(host))
        .args(["-C", path, "fetch", "--quiet"]))
    .map(|_| ())
}

/// Collect everything for one repository, with the [`RepoDetails`] for the
/// phones when `details` is set. Blocking; call from a worker thread.
pub fn fetch_status(stored: &RepoEntry, fetch_local_clone: bool, details: bool) -> RepoStatus {
    // Pick up remote changes (renames, moved origin) in the clone.
    let resolved = resolve_clone(Path::new(&stored.path));
    let repo = resolved.as_ref().unwrap_or(stored);
    let local_err = resolved.as_ref().err().map(|e| format!("{e:#}"));
    let resolved_entry = resolved.as_ref().ok().cloned();
    // Run the independent calls in parallel.
    std::thread::scope(|s| {
        let ip = s.spawn(|| fetch_issues_and_prs(repo));
        let dep = s.spawn(|| fetch_dependabot(repo));
        let cs = s.spawn(|| fetch_code_scanning(repo));
        let ss = s.spawn(|| fetch_secret_scanning(repo));
        let det = details.then(|| s.spawn(|| fetch_details(repo)));
        let local = match local_err {
            Some(e) => Err(e),
            None => {
                let fetch_err = if fetch_local_clone {
                    git_fetch(&repo.path, &repo.host).err()
                } else {
                    None
                };
                fetch_local(&repo.path).and_then(|l| match fetch_err {
                    Some(e) => Err(format!("git fetch failed: {e}")),
                    None => Ok(l),
                })
            }
        };
        let (issues, prs) = ip
            .join()
            .unwrap_or_else(|_| (Err("panic".into()), Err("panic".into())));
        RepoStatus {
            issues,
            prs,
            dependabot: dep.join().unwrap_or_else(|_| Err("panic".into())),
            code_scanning: cs.join().unwrap_or_else(|_| Err("panic".into())),
            secret_scanning: ss.join().unwrap_or_else(|_| Err("panic".into())),
            local,
            resolved: resolved_entry,
            details: det.map(|d| d.join().unwrap_or_else(|_| Err("panic".into()))),
            fetched_at: std::time::SystemTime::now(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pull_requests() {
        let nodes: Value = serde_json::from_str(
            r#"[{"number": 7, "title": "Fix it", "url": "https://github.com/o/r/pull/7",
                 "isDraft": false, "reviewDecision": "APPROVED", "mergeable": "MERGEABLE",
                 "author": {"__typename": "User", "login": "alice"}, "headRefName": "fix", "baseRefName": "master",
                 "createdAt": "2026-12-01T10:00:00Z", "updatedAt": "2026-12-02T10:00:00Z",
                 "additions": 10, "deletions": 2, "changedFiles": 3,
                 "comments": {"totalCount": 4},
                 "labels": {"nodes": [{"name": "bug", "color": "d73a4a"}]},
                 "reviewRequests": {"nodes": [{"requestedReviewer": {"login": "bob"}},
                                              {"requestedReviewer": {"name": "core"}}]},
                 "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "FAILURE"}}}]}},
                {"number": 8, "title": "Draft", "url": "u", "isDraft": true,
                 "reviewDecision": null, "author": null,
                 "commits": {"nodes": [{"commit": {"statusCheckRollup": null}}]}},
                {"number": 9, "author": {"__typename": "Bot", "login": "dependabot"}}]"#,
        )
        .unwrap();
        let prs = parse_pull_requests(&nodes, "Alice");
        assert_eq!(prs.len(), 3);
        assert_eq!(prs[0].author, "alice");
        assert_eq!(prs[0].author_kind, AuthorKind::Viewer);
        assert_eq!(prs[1].author_kind, AuthorKind::Other);
        assert_eq!(prs[2].author_kind, AuthorKind::Bot);
        assert_eq!(prs[0].review_decision.as_deref(), Some("APPROVED"));
        assert_eq!(prs[0].labels, vec![("bug".into(), "d73a4a".into())]);
        assert_eq!(prs[0].requested_reviewers, vec!["bob", "core"]);
        assert_eq!(prs[0].checks.as_deref(), Some("FAILURE"));
        assert_eq!(prs[1].author, "ghost");
        assert!(prs[1].is_draft);
        assert_eq!(prs[1].checks, None);
    }

    #[test]
    fn parses_details() {
        let r: Value = serde_json::from_str(
            r#"{"defaultBranchRef": {"name": "main", "target": {"history": {"nodes": [
                  {"oid": "abc123", "messageHeadline": "Fix CI", "committedDate": "2026-12-20T10:00:00Z",
                   "author": {"name": "Alice A", "user": {"login": "alice"}},
                   "statusCheckRollup": {"state": "FAILURE"}},
                  {"oid": "def456", "messageHeadline": "Start", "committedDate": "2026-12-19T10:00:00Z",
                   "author": {"name": "Bob B", "user": null}, "statusCheckRollup": null}]}}},
                "pullRequests": {"totalCount": 31, "nodes": [
                  {"number": 7, "title": "Fix it", "url": "u", "isDraft": false,
                   "reviewDecision": "CHANGES_REQUESTED", "mergeable": "CONFLICTING",
                   "updatedAt": "2026-12-21T10:00:00Z", "headRefName": "fix",
                   "author": {"__typename": "User", "login": "carol"},
                   "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "SUCCESS"}}}]}}]}}"#,
        )
        .unwrap();
        let d = parse_details(&r).unwrap();
        assert_eq!((d.default_branch.as_str(), d.open_prs), ("main", 31));
        assert_eq!(d.commits.len(), 2);
        assert_eq!(d.commits[0].author, "alice");
        assert_eq!(d.commits[0].checks.as_deref(), Some("FAILURE"));
        // Without a GitHub account, the git name.
        assert_eq!(
            (d.commits[1].author.as_str(), d.commits[1].checks.as_deref()),
            ("Bob B", None)
        );
        let pr = &d.prs[0];
        assert_eq!(
            (pr.number, pr.author.as_str(), pr.head_ref.as_str()),
            (7, "carol", "fix")
        );
        assert_eq!(pr.mergeable, "CONFLICTING");
        assert_eq!(pr.review_decision.as_deref(), Some("CHANGES_REQUESTED"));
        assert_eq!(pr.checks.as_deref(), Some("SUCCESS"));
        // An empty repository has no default branch.
        let empty: Value = serde_json::from_str(
            r#"{"defaultBranchRef": null, "pullRequests": {"totalCount": 0, "nodes": []}}"#,
        )
        .unwrap();
        let d = parse_details(&empty).unwrap();
        assert!(d.default_branch.is_empty() && d.commits.is_empty() && d.prs.is_empty());
        assert!(parse_details(&Value::Null).is_err());
    }

    #[test]
    fn parses_thread_permissions_and_reviews() {
        let nodes: Value = serde_json::from_str(
            r#"[{"id": "T1", "viewerCanResolve": true, "viewerCanUnresolve": false,
                 "viewerCanReply": true, "path": "a.rs", "line": 3, "isResolved": false,
                 "comments": {"nodes": [{"id": "C1", "author": {"login": "me"}, "body": "x",
                   "viewerCanDelete": true, "viewerCanMinimize": true,
                   "isMinimized": true, "minimizedReason": "OFF_TOPIC"}]}}]"#,
        )
        .unwrap();
        let t = &parse_review_threads(&nodes)[0];
        assert_eq!(t.id, "T1");
        assert!(t.can_resolve && t.can_reply && !t.can_unresolve);
        let c = &t.comments[0];
        assert_eq!(c.id, "C1");
        assert!(c.can_delete && c.can_minimize && c.is_minimized);
        assert_eq!(c.minimized_reason.as_deref(), Some("off topic"));

        let reviews: Value = serde_json::from_str(
            r#"[{"id": "R1", "state": "APPROVED", "author": {"login": "al"}, "body": "ok",
                 "submittedAt": "2026-12-01T10:00:00Z", "url": "u"},
                {"id": "R2", "state": "PENDING", "author": {"login": "me"}, "body": ""}]"#,
        )
        .unwrap();
        let r = parse_reviews(&reviews);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].id.as_str(), r[0].state.as_str()), ("R1", "APPROVED"));
    }

    #[test]
    fn builds_review_payloads() {
        let r = ReviewSubmission {
            number: 3,
            commit: "abc".into(),
            event: "REQUEST_CHANGES",
            body: "Please fix".into(),
            comments: vec![
                SubmitComment {
                    path: "a.rs".into(),
                    line: 12,
                    start_line: Some(10),
                    side: "RIGHT",
                    body: "Range".into(),
                },
                SubmitComment {
                    path: "b.rs".into(),
                    line: 4,
                    start_line: Some(4),
                    side: "LEFT",
                    body: "One".into(),
                },
            ],
        };
        let v = review_payload(&r);
        assert_eq!(v["commit_id"], "abc");
        assert_eq!(v["event"], "REQUEST_CHANGES");
        assert_eq!(v["body"], "Please fix");
        assert_eq!(v["comments"][0]["start_line"], 10);
        assert_eq!(v["comments"][0]["start_side"], "RIGHT");
        assert!(v["comments"][1].get("start_line").is_none());
        assert_eq!(v["comments"][1]["side"], "LEFT");
        let plain = review_payload(&ReviewSubmission {
            body: String::new(),
            comments: vec![],
            event: "APPROVE",
            ..r
        });
        assert!(plain.get("body").is_none());
    }

    #[test]
    fn parses_rest_pull_requests() {
        let p: Value = serde_json::from_str(
            r#"{"number": 5, "node_id": "PR_x", "title": "T", "html_url": "u",
                "user": {"login": "al"}, "draft": false, "body": "Text",
                "head": {"ref": "f", "sha": "h1", "repo": {"full_name": "a/r"}},
                "base": {"ref": "main", "sha": "b1", "repo": {"full_name": "o/r"}},
                "additions": 3, "deletions": 1, "changed_files": 2}"#,
        )
        .unwrap();
        let (pr, body) = parse_rest_pull_request(&p);
        assert_eq!(
            (pr.number, pr.head_oid.as_str(), pr.base_ref.as_str()),
            (5, "h1", "main")
        );
        assert!(pr.is_cross_repository);
        assert_eq!(body, "Text");
    }

    #[test]
    fn summarises_pull_requests_by_author() {
        let page: Value = serde_json::from_str(
            r#"{"nodes": [
                {"isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
                 "author": {"__typename": "User", "login": "me"}},
                {"isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
                 "author": {"__typename": "User", "login": "carol"}},
                {"isDraft": true, "reviewDecision": "REVIEW_REQUIRED",
                 "author": {"__typename": "User", "login": "dave"}},
                {"isDraft": false, "reviewDecision": "APPROVED", "author": null},
                {"isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
                 "author": {"__typename": "Bot", "login": "renovate"}},
                {"isDraft": false, "reviewDecision": null,
                 "author": {"__typename": "User", "login": "github-actions[bot]"}}]}"#,
        )
        .unwrap();
        let mut s = PrSummary::default();
        add_to_summary(&mut s, &page, "ME");
        assert_eq!((s.mine, s.others, s.bots), (1, 3, 2));
        assert_eq!(s.draft, 1);
        assert_eq!(s.approved, 1);
        assert_eq!(s.review_required, 3);
        assert_eq!(s.others_review_required, 1);
    }

    #[test]
    fn parses_review_threads() {
        let nodes: Value = serde_json::from_str(
            r#"[{"path": "a.rs", "line": 12, "startLine": 10, "diffSide": "RIGHT",
                 "subjectType": "LINE", "isResolved": false, "isOutdated": false,
                 "comments": {"nodes": [{"author": {"login": "bob"}, "body": "Why?",
                   "createdAt": "2026-12-01T10:00:00Z", "url": "u"}]}},
                {"path": "b.rs", "line": null, "diffSide": "LEFT", "subjectType": "FILE",
                 "isResolved": true, "isOutdated": true,
                 "comments": {"nodes": [{"author": null, "body": "x"}]}}]"#,
        )
        .unwrap();
        let t = parse_review_threads(&nodes);
        assert_eq!(
            (t[0].line, t[0].start_line, t[0].left_side),
            (Some(12), Some(10), false)
        );
        assert_eq!(t[0].comments[0].author, "bob");
        assert!(t[1].left_side && t[1].file_level && t[1].is_resolved && t[1].is_outdated);
        assert_eq!(t[1].line, None);
        assert_eq!(t[1].comments[0].author, "ghost");
    }

    #[test]
    fn recognises_timeouts() {
        assert!(is_timeout("gh: HTTP 502"));
        assert!(is_timeout(
            "We couldn't respond to your request in time (timeout)"
        ));
        assert!(!is_timeout("HTTP 401: Bad credentials"));
    }

    #[test]
    fn recognises_refused_diffs() {
        assert!(is_diff_refused(
            "Sorry, the diff exceeded the maximum number of files (300). (HTTP 406)"
        ));
        assert!(is_diff_refused("the diff is too large"));
        assert!(!is_diff_refused("HTTP 404: Not Found"));
    }

    #[test]
    fn parses_paginated_output() {
        // Merged pages (current gh) and concatenated pages (gh < 2.48).
        assert_eq!(parse_pages("[1,2,3]").unwrap().len(), 3);
        assert_eq!(parse_pages("[1,2][3]\n[4]").unwrap().len(), 4);
        assert_eq!(parse_pages("[]").unwrap().len(), 0);
        assert!(parse_pages("{\"message\":\"x\"}").is_err());
    }

    #[test]
    fn parses_remotes() {
        let exp = Some(("github.com".into(), "o".into(), "r".into()));
        assert_eq!(parse_remote_url("git@github.com:o/r.git"), exp);
        assert_eq!(parse_remote_url("https://github.com/o/r"), exp);
        assert_eq!(parse_remote_url("https://github.com/o/r.git\n"), exp);
        assert_eq!(parse_remote_url("ssh://git@github.com:22/o/r.git"), exp);
        assert_eq!(
            parse_remote_url("https://user@ghe.corp.example/team/proj.git"),
            Some(("ghe.corp.example".into(), "team".into(), "proj".into()))
        );
    }
}

#[cfg(test)]
mod live {
    /// REPO_DIR: a clone of a repository whose recent PRs have review comments.
    #[test]
    #[ignore]
    fn live_review_threads() {
        let dir = std::env::var("REPO_DIR").unwrap();
        let r = super::resolve_clone(std::path::Path::new(&dir)).unwrap();
        let list = super::fetch_pull_requests_paged(&r, |_| {}).unwrap();
        let (mut prs_with, mut total, mut on_line, mut at_file, mut elsewhere) = (0, 0, 0, 0, 0);
        for p in list.prs.iter().take(40) {
            let threads = super::fetch_review_threads(&r, p.number).unwrap();
            if threads.is_empty() {
                continue;
            }
            let Ok((text, _)) = super::pull_request_diff(&r, p) else {
                continue;
            };
            let d = crate::diff::parse(&text);
            let pl = crate::review::place(&d, &threads, false);
            prs_with += 1;
            total += threads.len();
            on_line += pl.at_line.values().map(Vec::len).sum::<usize>();
            at_file += pl.at_file.values().map(Vec::len).sum::<usize>();
            elsewhere += pl.elsewhere.len();
            // Current (not outdated) line threads are on lines of the current
            // diff: they must all land on a line.
            for (ti, t) in threads.iter().enumerate() {
                if t.line.is_some() && !t.file_level && !t.is_outdated {
                    assert!(
                        pl.at_line.values().any(|v| v.contains(&ti)),
                        "#{}: thread on {}:{:?} (left: {}) not placed on a line",
                        p.number,
                        t.path,
                        t.line,
                        t.left_side
                    );
                }
            }
        }
        println!(
            "{prs_with} PRs with threads: {total} threads, {on_line} on lines, \
             {at_file} under file headers, {elsewhere} elsewhere"
        );
        assert!(total > 0, "no review threads found to test with");
    }

    /// REPO_DIR: a clone of a repository with stacked PRs (e.g. astral-sh/uv).
    #[test]
    #[ignore]
    fn live_stacks() {
        let dir = std::env::var("REPO_DIR").unwrap();
        let r = super::resolve_clone(std::path::Path::new(&dir)).unwrap();
        let prs = super::fetch_pull_requests(&r).unwrap();
        let info = crate::stack::compute(&prs);
        let stacked: Vec<usize> = (0..prs.len()).filter(|&i| info[i].is_stacked()).collect();
        println!("{} open PRs, {} in stacks", prs.len(), stacked.len());
        for &i in stacked.iter().filter(|&&i| info[i].depth >= 2).take(3) {
            let chain: Vec<String> = crate::stack::chain(&info, i)
                .iter()
                .map(|&c| format!("#{}", prs[c].number))
                .collect();
            println!("  {} <- {}", prs[info[i].root].base_ref, chain.join(" <- "));
        }
        // Merge readiness as the dialog shows it.
        let list = super::fetch_pull_requests_paged(&r, |_| {}).unwrap();
        println!("merge settings: {:?}", list.merge);
        let mut counts = std::collections::BTreeMap::new();
        for p in &list.prs {
            let k = match crate::merge::readiness(p) {
                crate::merge::Readiness::Ready { warning: None } => "ready".to_string(),
                crate::merge::Readiness::Ready { .. } => "ready (warning)".to_string(),
                crate::merge::Readiness::Waiting { reasons } => format!("waiting: {}", reasons[0]),
                crate::merge::Readiness::Behind => "behind".to_string(),
                crate::merge::Readiness::AutoMergeEnabled(_) => "auto-merge on".to_string(),
                crate::merge::Readiness::Blocked { reason } => format!("blocked: {reason}"),
                crate::merge::Readiness::Unknown => "unknown".to_string(),
            };
            *counts.entry(k).or_insert(0) += 1;
        }
        println!("readiness: {counts:?}");
        if std::env::var("SKIP_DIFFS").is_ok() {
            return;
        }
        // The deepest stacked PR: whole-stack diff from GitHub vs computed locally.
        let i = *stacked.iter().max_by_key(|&&i| info[i].depth).unwrap();
        let ctx = crate::stack::context(&prs, &info, i).unwrap();
        let pr = &prs[i];
        let this = crate::diff::parse(&super::pull_request_diff(&r, pr).unwrap().0);
        let (text, note) =
            super::stack_diff(&r, pr, &ctx.root_base_ref, &ctx.root_base_oid).unwrap();
        let whole = crate::diff::parse(&text);
        println!(
            "#{} (depth {}): this PR {} files +{} -{}; whole stack {} files +{} -{} {:?}",
            pr.number,
            info[i].depth,
            this.files.len(),
            this.additions(),
            this.deletions(),
            whole.files.len(),
            whole.additions(),
            whole.deletions(),
            note
        );
        let local = crate::diff::parse(
            &super::local_diff(&r, pr, &ctx.root_base_ref, &ctx.root_base_oid).unwrap(),
        );
        let summary = |d: &crate::diff::Diff| {
            let mut v: Vec<(String, u32, u32)> = d
                .files
                .iter()
                .map(|f| (f.path().to_string(), f.additions(), f.deletions()))
                .collect();
            v.sort();
            v
        };
        assert_eq!(
            summary(&whole),
            summary(&local),
            "GitHub and local whole-stack diffs differ"
        );
        println!("local whole-stack diff matches GitHub's");
    }

    /// The summary's counts by author must match the full pull request list.
    #[test]
    #[ignore]
    fn live_pr_summary() {
        use crate::model::AuthorKind;
        let dir = std::env::var("REPO_DIR").unwrap();
        let r = super::resolve_clone(std::path::Path::new(&dir)).unwrap();
        let (_, summary) = super::fetch_issues_and_prs(&r);
        let s = summary.unwrap();
        println!("{s:#?}");
        let list = super::fetch_pull_requests_paged(&r, |_| {}).unwrap();
        let count = |k| list.prs.iter().filter(|p| p.author_kind == k).count() as u32;
        println!(
            "viewer {:?}: list has {} PRs, {} mine, {} others, {} bots",
            list.viewer,
            list.prs.len(),
            count(AuthorKind::Viewer),
            count(AuthorKind::Other),
            count(AuthorKind::Bot)
        );
        assert!(s.complete);
        assert_eq!(s.mine + s.others + s.bots, s.open);
        assert_eq!(
            (s.mine, s.others, s.bots),
            (
                count(AuthorKind::Viewer),
                count(AuthorKind::Other),
                count(AuthorKind::Bot)
            )
        );
    }

    /// Fetches a PR's review state and decides, on an in-memory copy of its
    /// draft, whether the task would be settled. Writes nothing.
    /// REPO_DIR=<clone> PR=<number>.
    #[test]
    #[ignore]
    fn live_review_state() {
        let dir = std::env::var("REPO_DIR").unwrap();
        let number: u64 = std::env::var("PR").unwrap().parse().unwrap();
        let r = super::resolve_clone(std::path::Path::new(&dir)).unwrap();
        let st = super::fetch_review_state(&r, number).unwrap();
        println!("state {} viewer reviews {:?}", st.state, st.viewer_reviews);
        let path = crate::agent::draft_path(&r, number).unwrap();
        if let Some(mut d) = crate::agent::load(&path).unwrap() {
            println!("open since {:?}", d.open_since());
            let settled = d.settle_from_github(&st.state, &st.viewer_reviews);
            println!("would settle: {settled} {:?}", d.outcome);
        }
    }

    /// Reads threads and reviews, and sends every thread action a made-up id:
    /// GitHub checks the mutation and then fails to find the node, so nothing
    /// changes. REPO_DIR=<clone> PR=<number>.
    #[test]
    #[ignore]
    fn live_thread_ops_are_valid() {
        let dir = std::env::var("REPO_DIR").unwrap();
        let number: u64 = std::env::var("PR").unwrap().parse().unwrap();
        let r = super::resolve_clone(std::path::Path::new(&dir)).unwrap();
        for t in super::fetch_review_threads(&r, number).unwrap() {
            println!(
                "thread {} resolved={} can_resolve={} can_unresolve={} can_reply={}",
                t.id, t.is_resolved, t.can_resolve, t.can_unresolve, t.can_reply
            );
            for c in &t.comments {
                println!(
                    "  comment {} by {} can_delete={} can_minimize={} hidden={} {:?}",
                    c.id,
                    c.author,
                    c.can_delete,
                    c.can_minimize,
                    c.is_minimized,
                    c.minimized_reason
                );
            }
        }
        for rv in super::fetch_reviews(&r, number).unwrap() {
            println!("review {} {} by {}", rv.id, rv.state, rv.author);
        }
        use super::ThreadOp::*;
        let fake = || "PRRT_kwDONotARealNodeId0000".to_string();
        let ops = [
            Resolve {
                thread_id: fake(),
                reason: None,
            },
            Resolve {
                thread_id: fake(),
                reason: Some("why".into()),
            },
            Unresolve { thread_id: fake() },
            DeleteComment { comment_id: fake() },
            Hide {
                comment_id: fake(),
                classifier: "OUTDATED",
            },
            Unhide { comment_id: fake() },
            DismissReview {
                review_id: fake(),
                message: String::new(),
            },
        ];
        for op in ops {
            let e = format!("{:#}", super::run_thread_op(&r, &op).unwrap_err());
            println!("{op:?}\n  -> {e}");
            assert!(
                e.contains("Could not resolve to a node") || e.contains("NOT_FOUND"),
                "unexpected error (schema problem?): {e}"
            );
        }
    }

    /// REPO_DIR=<clone>: lists its files and branch.
    #[test]
    #[ignore]
    fn live_list_files() {
        let dir = std::env::var("REPO_DIR").unwrap();
        let (files, branch) = super::list_files(&dir).unwrap();
        println!(
            "{} files on {branch}; first: {:?}",
            files.len(),
            &files[..files.len().min(5)]
        );
        assert!(!files.is_empty());
        assert!(files.windows(2).all(|w| w[0] < w[1]));
    }

    /// REPO_DIR=<clone>: what the phones get of it.
    #[test]
    #[ignore]
    fn live_details() {
        let dir = std::env::var("REPO_DIR").unwrap();
        let r = super::resolve_clone(std::path::Path::new(&dir)).unwrap();
        let d = super::fetch_details(&r).unwrap();
        println!("{} open PRs on {}", d.open_prs, d.default_branch);
        for p in &d.prs {
            let (review, checks) = (&p.review_decision, &p.checks);
            println!(
                "#{} {:?} {review:?} {checks:?} {}",
                p.number, p.title, p.mergeable
            );
        }
        for c in &d.commits {
            println!(
                "{} {:?} {} {:?}",
                &c.oid[..7],
                c.headline,
                c.author,
                c.checks
            );
        }
        println!("{:#?}", super::fetch_local(&dir));
        assert!(!d.default_branch.is_empty() && !d.commits.is_empty());
    }

    #[test]
    #[ignore]
    fn live_fetch() {
        let dir = std::env::var("REPO_DIR").unwrap();
        let r = super::resolve_clone(std::path::Path::new(&dir)).unwrap();
        println!("{:#?}", super::fetch_status(&r, false, true));
        let prs = super::fetch_pull_requests(&r).unwrap();
        println!("{} open PRs", prs.len());
        for p in prs.iter().take(3) {
            println!("{p:#?}");
        }
        // Parse every open PR's diff and compare with GitHub's own counts.
        let mut mismatches = 0;
        for p in &prs {
            let text = match super::pull_request_diff(&r, p) {
                Ok((t, note)) => {
                    if let Some(n) = note {
                        println!("#{}: {n}", p.number);
                    }
                    t
                }
                Err(e) => {
                    println!("#{}: no diff: {e:#}", p.number);
                    continue;
                }
            };
            let d = crate::diff::parse(&text);
            let got = (d.files.len() as u32, d.additions(), d.deletions());
            let want = (p.changed_files, p.additions, p.deletions);
            if got != want {
                mismatches += 1;
                println!("#{}: parsed {got:?}, GitHub says {want:?}", p.number);
            }
        }
        println!("diffs checked: {}, mismatches: {mismatches}", prs.len());
    }
}
