//! `ghvisualize-agent`: lets an agent (or a person) prepare a pull request
//! review for ghvisualize. It writes notes, staged line comments and an
//! overall verdict into a local draft; nothing is posted to GitHub. The
//! ghvisualize app shows the draft in the pull request's diff window, where
//! the reviewer decides what to post.

use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use ghvisualize::agent::{
    self, DraftItem, ItemKind, ItemStatus, ReviewDraft, Side, Verdict, VerdictKind,
};
use ghvisualize::model::{PullRequest, RepoEntry};
use ghvisualize::{backend, diff};

mod help;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ghvisualize-agent: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Errors that come from how a command was called rather than from GitHub,
/// git or the file system.
fn is_usage_error(e: &anyhow::Error) -> bool {
    e.chain().count() == 1 && e.downcast_ref::<UsageError>().is_some()
}

#[derive(Debug)]
struct UsageError(String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// Fail with a usage error.
macro_rules! usage {
    ($($t:tt)*) => {
        return Err(anyhow::Error::new(UsageError(format!($($t)*))))
    };
}

/// Parsed `--name value` options and positional arguments.
#[derive(Default)]
struct Args {
    positional: Vec<String>,
    options: Vec<(String, String)>,
    json: bool,
    help: bool,
    version: bool,
}

impl Args {
    fn parse(raw: Vec<String>) -> Result<Self> {
        let mut a = Args::default();
        let mut it = raw.into_iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--json" => a.json = true,
                "-h" | "--help" => a.help = true,
                "-V" | "--version" => a.version = true,
                "-C" | "--repo" | "--body" | "--body-file" | "--file" | "--line"
                | "--start-line" | "--side" => {
                    let Some(v) = it.next() else {
                        usage!("{arg} needs a value");
                    };
                    let name = if arg == "-C" { "--repo".into() } else { arg };
                    if a.options.iter().any(|(n, _)| *n == name) {
                        usage!("{name} given twice");
                    }
                    a.options.push((name, v));
                }
                s if s.starts_with("--") && s.contains('=') => {
                    let (k, v) = s.split_once('=').unwrap();
                    let mut again = Args::parse(vec![k.to_string(), v.to_string()])?;
                    a.options.append(&mut again.options);
                }
                s if s.starts_with('-') && s != "-" => {
                    usage!("unknown option {s}")
                }
                _ => a.positional.push(arg),
            }
        }
        Ok(a)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn number(&self, name: &str) -> Result<Option<u32>> {
        self.get(name)
            .map(|v| {
                v.parse::<u32>().ok().filter(|&n| n > 0).ok_or_else(|| {
                    anyhow::Error::new(UsageError(format!(
                        "{name} must be a line number, not {v:?}"
                    )))
                })
            })
            .transpose()
    }

    fn body(&self) -> Result<Option<String>> {
        let text = match (self.get("--body"), self.get("--body-file")) {
            (Some(_), Some(_)) => usage!("give either --body or --body-file"),
            (Some("-"), None) => {
                let mut s = String::new();
                std::io::stdin()
                    .read_to_string(&mut s)
                    .context("reading the text from standard input")?;
                s
            }
            (Some(b), None) => b.to_string(),
            (None, Some(f)) => {
                std::fs::read_to_string(f).with_context(|| format!("reading {f}"))?
            }
            (None, None) => return Ok(None),
        };
        let text = text.trim().to_string();
        if text.is_empty() {
            usage!("the text is empty");
        }
        Ok(Some(text))
    }

    fn side(&self) -> Result<Side> {
        match self.get("--side") {
            None | Some("new") | Some("right") => Ok(Side::New),
            Some("old") | Some("left") => Ok(Side::Old),
            Some(s) => usage!("--side is new or old, not {s:?}"),
        }
    }

    /// Fail on options the command does not use, so typos are not ignored.
    fn only(&self, allowed: &[&str]) -> Result<()> {
        for (n, _) in &self.options {
            if n != "--repo" && !allowed.contains(&n.as_str()) {
                usage!("{n} does not apply to this command");
            }
        }
        Ok(())
    }
}

fn run(raw: Vec<String>) -> Result<()> {
    let args = Args::parse(raw.clone()).map_err(|e| {
        let page = match raw.iter().find(|t| help::command(t).is_some()) {
            Some(cmd) => format!("ghvisualize-agent {cmd} --help"),
            None => "ghvisualize-agent --help".to_string(),
        };
        anyhow!("{e} (see {page})")
    })?;
    if args.version {
        println!("ghvisualize-agent {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // "help [topic]", "<command> --help", "--help" or no arguments at all.
    let topic = match args.positional.first().map(String::as_str) {
        Some("help") => Some(args.positional.get(1).map(String::as_str)),
        first if args.help => Some(first),
        None => Some(None),
        _ => None,
    };
    if let Some(topic) = topic {
        match topic {
            None => print!("{}", help::OVERVIEW),
            Some("all") => print!("{}", help::all()),
            Some(name) => match help::command(name) {
                Some(page) => print!("{page}\n{}", help::FILES),
                None => bail!(
                    "no command {name:?}; the commands are {} (or \"all\")",
                    help::COMMANDS.join(", ")
                ),
            },
        }
        return Ok(());
    }
    let (cmd, rest) = args
        .positional
        .split_first()
        .ok_or_else(|| anyhow!("no command (see ghvisualize-agent --help)"))?;
    let cmd = cmd.as_str();
    if help::command(cmd).is_none() {
        bail!(
            "unknown command {cmd:?}; the commands are {} (see ghvisualize-agent --help)",
            help::COMMANDS.join(", ")
        );
    }
    // Errors about how the command was used point at its help page.
    let hint = format!("see ghvisualize-agent {cmd} --help");
    let number: u64 = rest
        .first()
        .ok_or_else(|| anyhow!("{cmd} needs a pull request number ({hint})"))?
        .trim_start_matches('#')
        .parse()
        .map_err(|_| anyhow!("{:?} is not a pull request number ({hint})", rest[0]))?;
    let extra = &rest[1..];
    let dir = args.get("--repo").unwrap_or(".");
    let repo = backend::resolve_clone(Path::new(dir))
        .with_context(|| format!("{dir} is not a clone of a GitHub repository"))?;
    let path = agent::draft_path(&repo, number)?;
    let result = run_command(cmd, number, extra, &args, &repo, &path);

    result.map_err(|e| {
        if is_usage_error(&e) {
            anyhow!("{e:#} ({hint})")
        } else {
            e
        }
    })
}

fn run_command(
    cmd: &str,
    number: u64,
    extra: &[String],
    args: &Args,
    repo: &RepoEntry,
    path: &Path,
) -> Result<()> {
    let no_extra = || -> Result<()> {
        if let Some(x) = extra.first() {
            usage!("unexpected argument {x:?}");
        }
        Ok(())
    };
    match cmd {
        "show" => {
            no_extra()?;
            args.only(&[])?;
            show(repo, number, path)
        }
        "note" | "comment" => {
            no_extra()?;
            args.only(&[
                "--body",
                "--body-file",
                "--file",
                "--line",
                "--start-line",
                "--side",
            ])?;
            let kind = if cmd == "note" {
                ItemKind::Note
            } else {
                ItemKind::Comment
            };
            add_item(repo, number, path, kind, args)
        }
        "verdict" => {
            args.only(&["--body", "--body-file"])?;
            let [kind] = extra else {
                usage!("verdict needs one of approve, approve-with-comment, request-changes");
            };
            let Some(kind) = VerdictKind::parse(kind) else {
                usage!(
                    "unknown verdict {kind:?}: use approve, approve-with-comment or request-changes"
                );
            };
            set_verdict(repo, number, path, kind, args.body()?)
        }
        "list" => {
            no_extra()?;
            args.only(&[])?;
            let draft = agent::load(path)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&draft)?);
            } else {
                match draft {
                    Some(d) => print!("{}", describe_draft(&d, None)),
                    None => println!("No draft for #{number}."),
                }
            }
            Ok(())
        }
        "remove" => {
            args.only(&[])?;
            if extra.is_empty() {
                usage!("remove needs item ids, as printed by list");
            }
            let mut d = agent::load(path)?.ok_or_else(|| anyhow!("no draft for #{number}"))?;
            for id in extra {
                if id == "verdict" {
                    d.verdict
                        .take()
                        .ok_or_else(|| anyhow!("there is no verdict"))?;
                } else {
                    let before = d.items.len();
                    d.items.retain(|i| i.id != *id);
                    if d.items.len() == before {
                        bail!(
                            "no item {id}; `ghvisualize-agent list {number}` shows the ids \
                             (nothing was removed)"
                        );
                    }
                }
            }
            agent::save(path, &mut d)?;
            println!("Removed {}.", extra.join(", "));
            Ok(())
        }
        "clear" => {
            no_extra()?;
            args.only(&[])?;
            match std::fs::remove_file(path) {
                Ok(()) => println!("Deleted the draft for #{number}."),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    println!("No draft for #{number}.")
                }
                Err(e) => return Err(e).context(format!("removing {}", path.display())),
            }
            Ok(())
        }
        other => usage!("unknown command {other:?}"),
    }
}

/// The pull request and its diff at the current head, with the diff cached
/// per commit so adding many comments does not download it each time.
fn pull_request_and_diff(
    repo: &RepoEntry,
    number: u64,
) -> Result<(PullRequest, String, diff::Diff)> {
    let (pr, body) = backend::fetch_pull_request(repo, number)
        .with_context(|| format!("fetching pull request #{number}"))?;
    let cache = agent::diff_cache_path(repo, number, &pr.head_oid)?;
    let text = match std::fs::read_to_string(&cache) {
        Ok(t) => t,
        Err(_) => {
            let (t, _) = backend::pull_request_diff(repo, &pr)
                .with_context(|| format!("fetching the diff of #{number}"))?;
            // Only the current head's diff is worth keeping.
            if let Some(dir) = cache.parent() {
                if let Ok(entries) = std::fs::read_dir(dir) {
                    let prefix = format!("{number}-");
                    for e in entries.flatten() {
                        if e.file_name().to_string_lossy().starts_with(&prefix) {
                            let _ = std::fs::remove_file(e.path());
                        }
                    }
                }
            }
            let _ = agent::write_atomic(&cache, t.as_bytes());
            t
        }
    };
    let d = diff::parse(&text);
    Ok((pr, body, d))
}

fn show(repo: &RepoEntry, number: u64, path: &Path) -> Result<()> {
    let (pr, body, d) = pull_request_and_diff(repo, number)?;
    println!("#{} {}", pr.number, pr.title);
    println!("{}", pr.url);
    println!(
        "author: {}  base: {} <- head: {}  head commit: {}{}",
        pr.author,
        pr.base_ref,
        pr.head_ref,
        pr.head_oid,
        if pr.is_draft { "  (draft)" } else { "" }
    );
    println!(
        "{} files changed, +{} -{}",
        d.files.len(),
        d.additions(),
        d.deletions()
    );
    if !body.trim().is_empty() {
        println!("\n--- description ---\n{}", body.trim());
    }
    match backend::fetch_review_threads(repo, number) {
        Ok(threads) => {
            let open: Vec<_> = threads.iter().filter(|t| !t.is_resolved).collect();
            if !open.is_empty() {
                println!("\n--- unresolved review threads ({}) ---", open.len());
                for t in open {
                    let at = match t.line {
                        Some(l) if !t.is_outdated => format!("{}:{l}", t.path),
                        _ => format!("{} (outdated)", t.path),
                    };
                    for (i, c) in t.comments.iter().enumerate() {
                        let first = c.body.lines().next().unwrap_or("");
                        let lead = if i == 0 { at.as_str() } else { "  reply" };
                        println!("{lead}  {}: {first}", c.author);
                    }
                }
            }
        }
        Err(e) => println!("\n(review threads unavailable: {e:#})"),
    }
    if let Some(draft) = agent::load(path)? {
        println!("\n--- current draft ---");
        print!("{}", describe_draft(&draft, Some(&pr.head_oid)));
    }
    println!("\n--- diff (old and new line numbers) ---");
    print!("{}", agent::format_numbered_diff(&d));
    Ok(())
}

fn add_item(repo: &RepoEntry, number: u64, path: &Path, kind: ItemKind, args: &Args) -> Result<()> {
    let Some(body) = args.body()? else {
        usage!("--body or --body-file is required");
    };
    let file = args
        .get("--file")
        .map(|f| f.trim_start_matches("./").to_string());
    let line = args.number("--line")?;
    let start_line = args.number("--start-line")?;
    let side = args.side()?;
    if file.is_none() && (line.is_some() || start_line.is_some()) {
        usage!("--line needs --file");
    }
    if line.is_none() && (start_line.is_some() || args.get("--side").is_some()) {
        usage!("--start-line and --side need --line");
    }
    if kind == ItemKind::Comment && (file.is_none() || line.is_none()) {
        usage!(
            "a staged comment needs --file and --line; use `note` for remarks about the \
             change in general or a whole file"
        );
    }
    let (pr, _, d) = pull_request_and_diff(repo, number)?;
    if let (Some(f), Some(l)) = (&file, line) {
        if let Err(e) = agent::check_line(&d, f, l, start_line, side) {
            if kind == ItemKind::Comment {
                return Err(e);
            }
            eprintln!(
                "warning: {f}:{l} is not in the diff; the app shows the note under the file's header"
            );
        }
    } else if let Some(f) = &file {
        if !d.files.iter().any(|x| x.new_path == *f || x.old_path == *f) {
            eprintln!("warning: {f} is not changed by this pull request");
        }
    }
    let mut draft = agent::load(path)?.unwrap_or_else(|| ReviewDraft::new(repo, number));
    let item = DraftItem {
        id: String::new(),
        kind,
        path: file,
        line,
        start_line: start_line.filter(|&s| Some(s) != line),
        side,
        body,
        commit: pr.head_oid.clone(),
        status: ItemStatus::Pending,
        created_at: agent::now_utc(),
    };
    let what = match kind {
        ItemKind::Note => "note",
        ItemKind::Comment => "staged comment",
    };
    let at = item.location();
    let id = draft.add(item);
    agent::save(path, &mut draft)?;
    println!("Added {what} {id} ({at}).");
    Ok(())
}

fn set_verdict(
    repo: &RepoEntry,
    number: u64,
    path: &Path,
    kind: VerdictKind,
    body: Option<String>,
) -> Result<()> {
    let body = body.unwrap_or_default();
    match kind {
        VerdictKind::Approve if !body.is_empty() => {
            usage!("approve takes no text; use approve-with-comment")
        }
        VerdictKind::ApproveWithComment | VerdictKind::RequestChanges if body.is_empty() => {
            usage!("{} needs --body", kind.name())
        }
        _ => {}
    }
    let (pr, _) = backend::fetch_pull_request(repo, number)
        .with_context(|| format!("fetching pull request #{number}"))?;
    let mut draft = agent::load(path)?.unwrap_or_else(|| ReviewDraft::new(repo, number));
    let replaced = draft.verdict.is_some();
    draft.verdict = Some(Verdict {
        kind,
        body,
        commit: pr.head_oid,
        created_at: agent::now_utc(),
    });
    agent::save(path, &mut draft)?;
    println!(
        "{} the verdict: {}.",
        if replaced { "Replaced" } else { "Set" },
        kind.label()
    );
    Ok(())
}

/// The draft as text. With `head`, items on older commits are marked.
fn describe_draft(d: &ReviewDraft, head: Option<&str>) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let old = |commit: &str| match head {
        Some(h) if h != commit => " [older commit]",
        _ => "",
    };
    match &d.verdict {
        Some(v) => {
            let _ = writeln!(out, "verdict: {}{}", v.kind.label(), old(&v.commit));
            for l in v.body.lines() {
                let _ = writeln!(out, "    {l}");
            }
        }
        None => {
            let _ = writeln!(out, "verdict: (none)");
        }
    }
    for i in &d.items {
        let kind = match i.kind {
            ItemKind::Note => "note",
            ItemKind::Comment => "comment",
        };
        let status = match (i.kind, i.status) {
            (_, ItemStatus::Posted) => " [posted]",
            (ItemKind::Comment, ItemStatus::Skipped) => " [left out]",
            _ => "",
        };
        let _ = writeln!(
            out,
            "{} {kind} {}{status}{}",
            i.id,
            i.location(),
            old(&i.commit)
        );
        for l in i.body.lines() {
            let _ = writeln!(out, "    {l}");
        }
    }
    if d.items.is_empty() {
        let _ = writeln!(out, "(no notes or comments)");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_arguments() {
        let a = Args::parse(args(&[
            "comment",
            "12",
            "--file=src/a.rs",
            "--line",
            "7",
            "-C",
            "/x",
            "--side",
            "old",
        ]))
        .unwrap();
        assert_eq!(a.positional, vec!["comment", "12"]);
        assert_eq!(a.get("--file"), Some("src/a.rs"));
        assert_eq!(a.get("--repo"), Some("/x"));
        assert_eq!(a.number("--line").unwrap(), Some(7));
        assert_eq!(a.side().unwrap(), Side::Old);
        assert!(a.only(&["--file", "--line", "--side"]).is_ok());
        assert!(a.only(&["--file"]).is_err());
        assert!(Args::parse(args(&["--line"])).is_err());
        assert!(Args::parse(args(&["--bogus"])).is_err());
        assert!(Args::parse(args(&["--line", "1", "--line", "2"])).is_err());
        let a = Args::parse(args(&["--line", "0"])).unwrap();
        assert!(a.number("--line").is_err());
    }

    #[test]
    fn routes_help() {
        for a in [
            vec![],
            vec!["--help"],
            vec!["-h"],
            vec!["help"],
            vec!["help", "all"],
            vec!["help", "comment"],
            vec!["comment", "--help"],
            vec!["-C", "/nonexistent", "verdict", "12", "-h"],
            vec!["--version"],
        ] {
            assert!(run(args(&a)).is_ok(), "{a:?}");
        }
        // A body of "--help" is text, not a request for help.
        assert!(
            Args::parse(args(&["note", "1", "--body", "--help"]))
                .unwrap()
                .help
                == false
        );
        let err = |a: &[&str]| format!("{:#}", run(args(a)).unwrap_err());
        assert!(err(&["help", "bogus"]).contains("show, note, comment"));
        assert!(err(&["bogus", "1"]).contains("show, note, comment"));
        assert!(err(&["note"]).contains("ghvisualize-agent note --help"));
        assert!(err(&["note", "x"]).contains("ghvisualize-agent note --help"));
        assert!(err(&["comment", "1", "--bogus"]).contains("ghvisualize-agent comment --help"));
        assert!(err(&["comment", "1", "--line"]).contains("ghvisualize-agent comment --help"));
    }

    #[test]
    fn every_command_has_a_full_help_page() {
        for name in help::COMMANDS {
            let page = help::command(name).unwrap();
            assert!(
                page.starts_with(&format!("ghvisualize-agent {name}:")),
                "{name}"
            );
            assert!(page.contains("Usage:"), "{name}");
            assert!(page.contains("Example"), "{name}");
            assert!(help::OVERVIEW.contains(&format!("  {name} ")), "{name}");
        }
        assert!(help::all().contains(help::COMMENT));
    }

    /// Runs every command against a real pull request:
    /// REPO_DIR=<clone> PR=<number> GHVISUALIZE_REVIEWS_DIR=<scratch dir>
    /// cargo test --bin ghvisualize-agent live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_commands() {
        assert!(std::env::var_os("GHVISUALIZE_REVIEWS_DIR").is_some());
        let dir = std::env::var("REPO_DIR").unwrap();
        let pr = std::env::var("PR").unwrap();
        let file = std::env::var("FILE").unwrap();
        let line = std::env::var("LINE").unwrap();
        let cmd = |a: &[&str]| {
            let mut v = args(&["-C", &dir]);
            v.extend(args(a));
            let r = run(v);
            println!(
                "$ {} -> {:?}",
                a.join(" "),
                r.as_ref().map_err(|e| format!("{e:#}"))
            );
            r
        };
        cmd(&["clear", &pr]).unwrap();
        cmd(&["show", &pr]).unwrap();
        cmd(&["note", &pr, "--body", "General remark"]).unwrap();
        cmd(&["note", &pr, "--file", &file, "--body", "About the file"]).unwrap();
        cmd(&[
            "comment", &pr, "--file", &file, "--line", &line, "--body", "Staged",
        ])
        .unwrap();
        // Not in the diff: refused for comments, kept for notes.
        assert!(
            cmd(&[
                "comment", &pr, "--file", &file, "--line", "99999", "--body", "x"
            ])
            .is_err()
        );
        cmd(&[
            "note",
            &pr,
            "--file",
            &file,
            "--line",
            "99999",
            "--body",
            "Elsewhere",
        ])
        .unwrap();
        assert!(
            cmd(&[
                "comment",
                &pr,
                "--file",
                "no/such/file",
                "--line",
                "1",
                "--body",
                "x"
            ])
            .is_err()
        );
        assert!(cmd(&["verdict", &pr, "request-changes"]).is_err());
        cmd(&[
            "verdict",
            &pr,
            "approve-with-comment",
            "--body",
            "Looks good",
        ])
        .unwrap();
        cmd(&["list", &pr]).unwrap();
        cmd(&["remove", &pr, "n1"]).unwrap();
        assert!(cmd(&["remove", &pr, "n1"]).is_err());
        cmd(&["list", &pr, "--json"]).unwrap();
        cmd(&["clear", &pr]).unwrap();
    }
}
