//! Data collection through the `gh` and `git` command line tools.

use std::path::Path;
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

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

fn gh(host: &str) -> Command {
    let mut c = Command::new("gh");
    // GH_HOST makes `gh` pick the right enterprise credentials.
    c.env("GH_HOST", host);
    c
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

/// Turn user input into a repo entry. Accepts:
/// - a path to a local clone (remote `origin` is used, or the first remote)
/// - `owner/name` (github.com)
/// - `host/owner/name`
/// - a full https/ssh URL
pub fn resolve_input(input: &str) -> Result<RepoEntry> {
    let input = input.trim();
    if input.is_empty() {
        bail!("empty input");
    }
    let expanded = if let Some(rest) = input.strip_prefix("~/") {
        std::env::var("HOME").map(|h| format!("{h}/{rest}")).unwrap_or(input.to_string())
    } else {
        input.to_string()
    };
    let path = Path::new(&expanded);
    if path.is_dir() {
        let top = run(Command::new("git").arg("-C").arg(path).args(["rev-parse", "--show-toplevel"]))
            .context("not a git repository")?;
        let top = top.trim().to_string();
        let remote_url = run(Command::new("git").arg("-C").arg(&top).args(["remote", "get-url", "origin"]))
            .or_else(|_| -> Result<String> {
                let remotes = run(Command::new("git").arg("-C").arg(&top).arg("remote"))?;
                let first = remotes.lines().next().ok_or_else(|| anyhow!("repository has no remotes"))?;
                run(Command::new("git").arg("-C").arg(&top).args(["remote", "get-url", first]))
            })?;
        let (host, owner, name) = parse_remote_url(&remote_url)
            .ok_or_else(|| anyhow!("cannot parse remote URL {}", remote_url.trim()))?;
        return Ok(RepoEntry { host, owner, name, local_path: Some(top) });
    }
    if let Some(parsed) = parse_remote_url(input).filter(|_| input.contains("://") || input.contains('@')) {
        let (host, owner, name) = parsed;
        return Ok(RepoEntry { host, owner, name, local_path: None });
    }
    let parts: Vec<&str> = input.trim_end_matches(".git").split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        [owner, name] => Ok(RepoEntry {
            host: "github.com".into(),
            owner: owner.to_string(),
            name: name.to_string(),
            local_path: None,
        }),
        [host, owner, name] => Ok(RepoEntry {
            host: host.to_string(),
            owner: owner.to_string(),
            name: name.to_string(),
            local_path: None,
        }),
        _ => bail!("expected a local path, owner/repo, host/owner/repo or a URL"),
    }
}

const SUMMARY_QUERY: &str = r#"
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    issues(states: OPEN) { totalCount }
    unassigned: issues(states: OPEN, filterBy: {assignee: null}) { totalCount }
    pullRequests(states: OPEN, first: 100) {
      totalCount
      nodes { isDraft reviewDecision }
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

fn graphql(repo: &RepoEntry, query: &str, cursor: Option<&str>) -> Result<Value> {
    let q = format!("query={query}");
    let o = format!("owner={}", repo.owner);
    let n = format!("name={}", repo.name);
    let mut args = vec!["api", "graphql", "--hostname", &repo.host, "-f", &q, "-F", &o, "-F", &n];
    let c;
    if let Some(cur) = cursor {
        c = format!("cursor={cur}");
        args.extend(["-f", &c]);
    }
    let v = gh_json(&repo.host, &args)?;
    if let Some(errs) = v.get("errors").and_then(|e| e.as_array()).filter(|e| !e.is_empty()) {
        bail!("{}", errs[0]["message"].as_str().unwrap_or("GraphQL error"));
    }
    Ok(v)
}

fn fetch_issues_and_prs(repo: &RepoEntry) -> (Section<IssueSummary>, Section<PrSummary>) {
    let v = match graphql(repo, SUMMARY_QUERY, None) {
        Ok(v) => v,
        Err(e) => {
            let e = e.to_string();
            return (Err(e.clone()), Err(e));
        }
    };
    let r = &v["data"]["repository"];
    let count = |x: &Value| x["totalCount"].as_u64().unwrap_or(0) as u32;
    let issues = IssueSummary { open: count(&r["issues"]), unassigned: count(&r["unassigned"]) };
    let mut prs = PrSummary { open: count(&r["pullRequests"]), ..Default::default() };
    for n in r["pullRequests"]["nodes"].as_array().into_iter().flatten() {
        if n["isDraft"].as_bool().unwrap_or(false) {
            prs.draft += 1;
            continue;
        }
        match n["reviewDecision"].as_str() {
            Some("APPROVED") => prs.approved += 1,
            Some("CHANGES_REQUESTED") => prs.changes_requested += 1,
            Some("REVIEW_REQUIRED") => prs.review_required += 1,
            _ => {}
        }
    }
    (Ok(issues), Ok(prs))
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
            counts.add(n["securityVulnerability"]["severity"].as_str().unwrap_or(""));
        }
        let page = &alerts["pageInfo"];
        if page["hasNextPage"].as_bool() == Some(true) {
            cursor = page["endCursor"].as_str().map(String::from);
        } else {
            return Ok(counts);
        }
    }
}

/// Fetch all pages of a REST list endpoint. `--slurp` wraps pages in an outer array.
fn rest_list(repo: &RepoEntry, endpoint: &str) -> Result<Vec<Value>> {
    let path = format!("repos/{}/{}/{}", repo.owner, repo.name, endpoint);
    let v = gh_json(&repo.host, &["api", "--hostname", &repo.host, "--paginate", "--slurp", &path])?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .flat_map(|page| page.as_array().cloned().unwrap_or_default())
        .collect())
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
    let alerts = rest_list(repo, "code-scanning/alerts?state=open&per_page=100").map_err(short_err)?;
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
    let out = run(Command::new("git").args(["-C", path, "status", "--porcelain=v2", "--branch"]))
        .map_err(|e| e.to_string())?;
    let mut s = LocalSummary::default();
    for line in out.lines() {
        if let Some(b) = line.strip_prefix("# branch.head ") {
            s.branch = b.to_string();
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

/// Optionally `git fetch` the local clone so ahead/behind is up to date.
pub fn git_fetch(path: &str) -> Result<()> {
    run(Command::new("git").args(["-C", path, "fetch", "--quiet"])).map(|_| ())
}

/// Collect everything for one repository. Blocking; call from a worker thread.
pub fn fetch_status(repo: &RepoEntry, fetch_local_clone: bool) -> RepoStatus {
    // Run the independent network calls in parallel.
    std::thread::scope(|s| {
        let ip = s.spawn(|| fetch_issues_and_prs(repo));
        let dep = s.spawn(|| fetch_dependabot(repo));
        let cs = s.spawn(|| fetch_code_scanning(repo));
        let ss = s.spawn(|| fetch_secret_scanning(repo));
        let local = repo.local_path.as_deref().map(|p| {
            let mut fetch_err = None;
            if fetch_local_clone {
                fetch_err = git_fetch(p).err();
            }
            fetch_local(p).and_then(|l| match fetch_err {
                Some(e) => Err(format!("git fetch failed: {e}")),
                None => Ok(l),
            })
        });
        let (issues, prs) = ip.join().unwrap_or_else(|_| (Err("panic".into()), Err("panic".into())));
        RepoStatus {
            issues,
            prs,
            dependabot: dep.join().unwrap_or_else(|_| Err("panic".into())),
            code_scanning: cs.join().unwrap_or_else(|_| Err("panic".into())),
            secret_scanning: ss.join().unwrap_or_else(|_| Err("panic".into())),
            local,
            fetched_at: std::time::SystemTime::now(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn resolves_shorthand() {
        let r = resolve_input("o/r").unwrap();
        assert_eq!((r.host.as_str(), r.owner.as_str(), r.name.as_str()), ("github.com", "o", "r"));
        let r = resolve_input("ghe.local/o/r").unwrap();
        assert_eq!(r.host, "ghe.local");
    }
}

#[cfg(test)]
mod live {
    #[test]
    #[ignore]
    fn live_fetch() {
        let r = super::resolve_input(&std::env::var("REPO").unwrap()).unwrap();
        println!("{:#?}", super::fetch_status(&r, false));
    }
}
