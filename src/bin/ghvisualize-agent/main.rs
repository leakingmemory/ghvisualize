// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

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

mod conversations;
mod help;
mod info;
mod questions;

/// Flags (options without a value) the tool knows.
const FLAGS: [&str; 9] = [
    "--failed",
    "--json",
    "--refresh",
    "--no-counts",
    "--review-requested",
    "--no-drafts",
    "--multiple",
    "--wait",
    "--all",
];

/// Options that may be given more than once.
const REPEATABLE: [&str; 2] = ["--option", "--ref"];

/// The exit status when a command succeeds; `answer` uses others to say
/// whether the question was answered.
static EXIT_STATUS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn set_exit_status(code: u8) {
    EXIT_STATUS.store(code, std::sync::atomic::Ordering::Relaxed);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(args) {
        Ok(()) => ExitCode::from(EXIT_STATUS.load(std::sync::atomic::Ordering::Relaxed)),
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
    flags: Vec<String>,
    help: bool,
    version: bool,
}

impl Args {
    fn parse(raw: Vec<String>) -> Result<Self> {
        let mut a = Args::default();
        let mut it = raw.into_iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                f if FLAGS.contains(&f) => {
                    if !a.flags.iter().any(|x| x == f) {
                        a.flags.push(arg);
                    }
                }
                "-h" | "--help" => a.help = true,
                "-V" | "--version" => a.version = true,
                "-C" | "--repo" | "-R" | "--repo-name" | "--body" | "--body-file" | "--file"
                | "--line" | "--start-line" | "--side" | "--max-age" | "--author" | "--limit"
                | "--title" | "--option" | "--ref" | "--text" | "--pr" | "--from" | "--timeout"
                | "--note" | "--task" => {
                    let Some(v) = it.next() else {
                        usage!("{arg} needs a value");
                    };
                    let name = match arg.as_str() {
                        "-C" => "--repo".into(),
                        "-R" => "--repo-name".into(),
                        _ => arg,
                    };
                    if !REPEATABLE.contains(&name.as_str())
                        && a.options.iter().any(|(n, _)| *n == name)
                    {
                        usage!("{name} given twice");
                    }
                    a.options.push((name, v));
                }
                s if s.starts_with("--") && s.contains('=') => {
                    let (k, v) = s.split_once('=').unwrap();
                    let again = Args::parse(vec![k.to_string(), v.to_string()])?;
                    for (n, v) in again.options {
                        if !REPEATABLE.contains(&n.as_str())
                            && a.options.iter().any(|(x, _)| *x == n)
                        {
                            usage!("{n} given twice");
                        }
                        a.options.push((n, v));
                    }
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

    /// Every value of a repeatable option, in order.
    fn all(&self, name: &str) -> Vec<&str> {
        self.options
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|f| f == name)
    }

    /// Fail on options the command does not use, so typos are not ignored.
    /// The repository options apply to every command.
    fn only(&self, allowed: &[&str]) -> Result<()> {
        let names = self.options.iter().map(|(n, _)| n).chain(&self.flags);
        for n in names {
            if !["--repo", "--repo-name"].contains(&n.as_str()) && !allowed.contains(&n.as_str()) {
                usage!("{n} does not apply to this command");
            }
        }
        Ok(())
    }

    /// --max-age in seconds (default 10 minutes); --refresh means 0.
    fn max_age(&self) -> Result<i64> {
        if self.flag("--refresh") {
            if self.get("--max-age").is_some() {
                usage!("give either --refresh or --max-age");
            }
            return Ok(0);
        }
        match self.get("--max-age") {
            None => Ok(info::DEFAULT_MAX_AGE),
            Some(v) => match v.parse::<i64>() {
                Ok(n) if n >= 0 => Ok(n),
                _ => usage!("--max-age is a number of seconds, not {v:?}"),
            },
        }
    }

    /// The repository: -R owner/name (one ghvisualize monitors), -C <clone>,
    /// or the clone around the current directory.
    fn repo(&self) -> Result<RepoEntry> {
        match (self.get("--repo"), self.get("--repo-name")) {
            (Some(_), Some(_)) => usage!("give either -C <clone> or -R <owner/name>"),
            (None, Some(name)) => info::find_known(name),
            (dir, None) => {
                let dir = dir.unwrap_or(".");
                backend::resolve_clone(Path::new(dir)).with_context(|| {
                    format!(
                        "{dir} is not a clone of a GitHub repository; pass -C <clone> or \
                         -R <owner/name> (`ghvisualize-agent repos` lists the known ones)"
                    )
                })
            }
        }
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
    let with_hint = |e: anyhow::Error| {
        if is_usage_error(&e) {
            anyhow!("{e:#} ({hint})")
        } else {
            e
        }
    };
    if cmd == "repos" || cmd == "prs" {
        return run_listing(cmd, rest, &args).map_err(with_hint);
    }
    if cmd == "instance-key" {
        return run_instance_key(rest, &args).map_err(with_hint);
    }
    if cmd == "phone-sync" {
        return run_phone_sync(rest, &args).map_err(with_hint);
    }
    if cmd == "statusline" {
        return run_statusline(rest, &args).map_err(with_hint);
    }
    if ["ask", "answer", "questions", "withdraw"].contains(&cmd) {
        return questions::run(cmd, rest, &args).map_err(with_hint);
    }
    if [
        "inbox", "read", "take", "release", "reply", "done", "agents",
    ]
    .contains(&cmd)
    {
        return conversations::run(cmd, rest, &args).map_err(with_hint);
    }
    let number: u64 = rest
        .first()
        .ok_or_else(|| anyhow!("{cmd} needs a pull request number ({hint})"))?
        .trim_start_matches('#')
        .parse()
        .map_err(|_| anyhow!("{:?} is not a pull request number ({hint})", rest[0]))?;
    let extra = &rest[1..];
    let repo = args.repo().map_err(with_hint)?;
    let path = agent::draft_path(&repo, number)?;
    run_command(cmd, number, extra, &args, &repo, &path).map_err(with_hint)
}

/// `instance-key`: print the public instance key, creating it if needed.
fn run_instance_key(rest: &[String], args: &Args) -> Result<()> {
    if let Some(x) = rest.first() {
        usage!("unexpected argument {x:?}");
    }
    args.only(&["--json"])?;
    let key = ghvisualize::instance_key::InstanceKey::load_or_create()?;
    let dir = ghvisualize::instance_key::key_dir().context("no data directory")?;
    let pub_path = dir.join("instance_key.pub");
    let line = std::fs::read_to_string(&pub_path)
        .unwrap_or_else(|_| key.public().to_line(""))
        .trim()
        .to_string();
    let fingerprint = key.public().fingerprint();
    if args.flag("--json") {
        let v = serde_json::json!({
            "algorithm": ghvisualize::instance_key::ALGORITHM,
            "fingerprint": fingerprint,
            "public_key": line,
            "public_key_file": pub_path,
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        println!("fingerprint: {fingerprint}");
        println!("public key:  {line}");
        println!("file:        {}", pub_path.display());
    }
    Ok(())
}

/// `phone-sync`: one sync with every paired phone.
fn run_phone_sync(rest: &[String], args: &Args) -> Result<()> {
    if let Some(x) = rest.first() {
        usage!("unexpected argument {x:?}");
    }
    args.only(&["--json"])?;
    let reports = ghvisualize::phone_sync::sync_all()?;
    if args.flag("--json") {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else if reports.is_empty() {
        println!("No phone is paired (pair one in ghvisualize: Settings → Phone pairing…).");
    }
    let mut failed = 0;
    for r in &reports {
        if !args.flag("--json") {
            println!("{}: {}", r.name, r.summary());
        }
        if r.error.is_some() {
            failed += 1;
        }
    }
    if failed > 0 {
        bail!("{failed} of {} phone(s) did not sync", reports.len());
    }
    Ok(())
}

/// `statusline`: Claude Code's status line command. Prints a short line
/// and keeps the plan's limits for the app. Whatever the input, it prints
/// what it can and succeeds: Claude Code waits for it and shows its output.
fn run_statusline(rest: &[String], args: &Args) -> Result<()> {
    use ghvisualize::claude_limits;
    use std::io::{IsTerminal, Write};
    if let Some(x) = rest.first() {
        usage!("unexpected argument {x:?}");
    }
    args.only(&[])?;
    if std::io::stdin().is_terminal() {
        usage!(
            "statusline reads Claude Code's status line JSON on standard input; \
             make it Claude Code's statusLine command"
        );
    }
    let mut raw = Vec::new();
    // A read error leaves what was read; the input is parsed or ignored.
    let _ = std::io::stdin()
        .take(claude_limits::MAX_INPUT)
        .read_to_end(&mut raw);
    let Some(report) = claude_limits::parse_report(&String::from_utf8_lossy(&raw)) else {
        return Ok(());
    };
    // Print first: a run cancelled while writing has still shown its line.
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", report.status_line()).and_then(|()| out.flush());
    drop(out);
    if let Some(limits) = &report.rate_limits {
        let written = claude_limits::state_path()
            .context("no directory for the limits file")
            .and_then(|path| {
                claude_limits::record(&path, &report.session, limits, claude_limits::now())
            });
        if let Err(e) = written {
            eprintln!("ghvisualize-agent statusline: {e:#}");
        }
    }
    Ok(())
}

/// The `repos` and `prs` commands, which take no pull request number.
fn run_listing(cmd: &str, rest: &[String], args: &Args) -> Result<()> {
    if let Some(x) = rest.first() {
        usage!("unexpected argument {x:?}");
    }
    let json = args.flag("--json");
    if cmd == "repos" {
        args.only(&["--json", "--refresh", "--max-age", "--no-counts"])?;
        if args.get("--repo").is_some() || args.get("--repo-name").is_some() {
            usage!("repos lists every repository; -C and -R do not apply");
        }
        let infos = info::repos(!args.flag("--no-counts"), args.max_age()?)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&infos)?);
        } else {
            print!("{}", info::format_repos(&infos));
        }
        return Ok(());
    }
    args.only(&[
        "--json",
        "--refresh",
        "--max-age",
        "--author",
        "--review-requested",
        "--no-drafts",
        "--limit",
    ])?;
    let author = args.get("--author").unwrap_or("all");
    if !["all", "others", "mine", "bots"].contains(&author) {
        usage!("--author is all, others, mine or bots, not {author:?}");
    }
    let limit = match args.get("--limit") {
        None => None,
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n > 0 => Some(n),
            _ => usage!("--limit is a positive number, not {v:?}"),
        },
    };
    let max_age = args.max_age()?;
    let repo = args.repo()?;
    let mut listing = info::prs(&repo, max_age)?;
    let total = listing.prs.len();
    info::PrFilter {
        author: author.to_string(),
        review_requested: args.flag("--review-requested"),
        drafts: !args.flag("--no-drafts"),
        limit,
    }
    .apply(&mut listing.prs);
    if json {
        println!("{}", serde_json::to_string_pretty(&listing)?);
    } else {
        print!("{}", info::format_prs(&listing, total));
    }
    Ok(())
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
            args.only(&["--json"])?;
            let draft = agent::load(path)?;
            if args.flag("--json") {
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
    draft.title = pr.title.clone();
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
    draft.title = pr.title.clone();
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
    if let Some(o) = &d.outcome {
        let recommended = o
            .recommended
            .map(|k| format!(", recommended {}", k.name()))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "outcome: {} at {}{recommended}{}",
            o.action,
            o.at,
            o.url
                .as_deref()
                .map(|u| format!(" {u}"))
                .unwrap_or_default()
        );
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

    /// repos and prs against the configuration in XDG_CONFIG_HOME:
    /// GHVISUALIZE_REVIEWS_DIR=<scratch> XDG_CONFIG_HOME=<scratch config>
    /// REPO_NAME=<owner/name> cargo test --bin ghvisualize-agent live_listing
    ///   -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_listing() {
        assert!(std::env::var_os("GHVISUALIZE_REVIEWS_DIR").is_some());
        let name = std::env::var("REPO_NAME").unwrap();
        let cmd = |a: &[&str]| {
            let t = std::time::Instant::now();
            let r = run(args(a));
            println!(
                "$ {} -> {:?} in {:.1}s",
                a.join(" "),
                r.as_ref().map_err(|e| format!("{e:#}")),
                t.elapsed().as_secs_f32()
            );
            r
        };
        cmd(&["repos", "--no-counts"]).unwrap();
        cmd(&["repos", "--refresh"]).unwrap();
        cmd(&["repos", "--json"]).unwrap();
        cmd(&["-R", &name, "prs", "--refresh", "--limit", "5"]).unwrap();
        // From the cache this time.
        cmd(&[
            "-R", &name, "prs", "--author", "bots", "--json", "--limit", "2",
        ])
        .unwrap();
        cmd(&["-R", &name, "prs", "--review-requested"]).unwrap();
        assert!(cmd(&["-R", "no/such", "prs"]).is_err());
        assert!(cmd(&["repos", "-R", &name]).is_err());
        assert!(cmd(&["prs", "--author", "x"]).is_err());
        assert!(cmd(&["prs", "--refresh", "--max-age", "5"]).is_err());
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

/// Posts a staged draft the way the app's submit dialog does, for testing
/// without the GUI: REPO_DIR, PR, EVENT (COMMENT|APPROVE|REQUEST_CHANGES).
#[cfg(test)]
mod live_submit {
    use super::*;

    #[test]
    #[ignore]
    fn live_submit_draft() {
        assert!(std::env::var_os("GHVISUALIZE_REVIEWS_DIR").is_some());
        let dir = std::env::var("REPO_DIR").unwrap();
        let number: u64 = std::env::var("PR").unwrap().parse().unwrap();
        let event: &'static str = match std::env::var("EVENT").unwrap().as_str() {
            "APPROVE" => "APPROVE",
            "REQUEST_CHANGES" => "REQUEST_CHANGES",
            _ => "COMMENT",
        };
        let repo = backend::resolve_clone(Path::new(&dir)).unwrap();
        let path = agent::draft_path(&repo, number).unwrap();
        let mut d = agent::load(&path).unwrap().expect("a draft");
        let staged: Vec<&DraftItem> = d
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Comment && i.status == ItemStatus::Pending)
            .collect();
        let commit = staged
            .first()
            .map(|i| i.commit.clone())
            .or_else(|| d.verdict.as_ref().map(|v| v.commit.clone()))
            .unwrap();
        let sub = backend::ReviewSubmission {
            number,
            commit,
            event,
            body: d
                .verdict
                .as_ref()
                .map(|v| v.body.clone())
                .unwrap_or_default(),
            comments: staged
                .iter()
                .map(|i| backend::SubmitComment {
                    path: i.path.clone().unwrap(),
                    line: i.line.unwrap(),
                    start_line: i.start_line,
                    side: i.side.api_name(),
                    body: i.body.clone(),
                })
                .collect(),
        };
        let ids: Vec<String> = staged.iter().map(|i| i.id.clone()).collect();
        let url = backend::submit_review(&repo, &sub).unwrap();
        println!("posted: {url}");
        for id in &ids {
            d.item_mut(id).unwrap().status = ItemStatus::Posted;
        }
        d.verdict = None;
        agent::save(&path, &mut d).unwrap();
        let threads = backend::fetch_review_threads(&repo, number).unwrap();
        for t in &threads {
            println!(
                "thread {}:{:?} by {}: {}",
                t.path, t.line, t.comments[0].author, t.comments[0].body
            );
        }
    }
}
