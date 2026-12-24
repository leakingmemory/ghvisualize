// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! The `ask`, `answer`, `questions` and `withdraw` commands: questions for
//! the user, answered in the ghvisualize app.

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use ghvisualize::backend;
use ghvisualize::conversation::{self, ConvStatus, Refusal};
use ghvisualize::model::parse_utc_timestamp;
use ghvisualize::question::{self, Choice, FileRef, Question, QuestionContext, Status, TextAnswer};

use super::{Args, UsageError, info, set_exit_status};

/// Exit statuses of `answer` and `ask --wait`.
const EXIT_PENDING: u8 = 2;
const EXIT_DECLINED: u8 = 3;
const EXIT_WITHDRAWN: u8 = 4;

fn usage(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(UsageError(msg.into()))
}

pub fn run(cmd: &str, rest: &[String], args: &Args) -> Result<()> {
    match cmd {
        "ask" => {
            if let Some(x) = rest.first() {
                return Err(usage(format!(
                    "unexpected argument {x:?}; the question goes in --body"
                )));
            }
            args.only(&[
                "--body",
                "--body-file",
                "--title",
                "--option",
                "--multiple",
                "--text",
                "--pr",
                "--ref",
                "--from",
                "--note",
                "--task",
                "--wait",
                "--timeout",
                "--json",
            ])?;
            ask(args)
        }
        "answer" => {
            args.only(&["--wait", "--timeout", "--json"])?;
            let [id] = rest else {
                return Err(usage("answer needs one question id, such as q3"));
            };
            answer(id, args)
        }
        "questions" => {
            if let Some(x) = rest.first() {
                return Err(usage(format!("unexpected argument {x:?}")));
            }
            args.only(&["--all", "--json"])?;
            list(args)
        }
        "withdraw" => {
            args.only(&[])?;
            if rest.is_empty() {
                return Err(usage("withdraw needs question ids, such as q3"));
            }
            for id in rest {
                withdraw(id)?;
            }
            Ok(())
        }
        _ => unreachable!(),
    }
}

fn timeout(args: &Args) -> Result<Option<Duration>> {
    match args.get("--timeout") {
        None => Ok(None),
        Some(_) if !args.flag("--wait") => Err(usage("--timeout needs --wait")),
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|&n| n > 0)
            .map(|n| Some(Duration::from_secs(n)))
            .ok_or_else(|| usage(format!("--timeout is a number of seconds, not {v:?}"))),
    }
}

fn ask(args: &Args) -> Result<()> {
    let Some(body) = args.body()? else {
        return Err(usage("the question goes in --body (or --body-file)"));
    };
    let options: Vec<Choice> = args
        .all("--option")
        .into_iter()
        .map(|o| {
            let (label, description) = match o.split_once("::") {
                Some((l, d)) => (l.trim(), d.trim()),
                None => (o.trim(), ""),
            };
            Choice {
                label: label.to_string(),
                description: description.to_string(),
            }
        })
        .collect();
    if options.iter().any(|o| o.label.is_empty()) {
        return Err(usage("an --option has no label"));
    }
    for (i, o) in options.iter().enumerate() {
        if options[..i].iter().any(|p| p.label == o.label) {
            return Err(usage(format!("the option {:?} is given twice", o.label)));
        }
    }
    if options.len() == 1 {
        return Err(usage(
            "one option is no choice; give two or more, or none for a text answer",
        ));
    }
    if args.flag("--multiple") && options.is_empty() {
        return Err(usage("--multiple needs options"));
    }
    let text = match args.get("--text") {
        None if options.is_empty() => TextAnswer::Required,
        None => TextAnswer::Optional,
        Some("none") => TextAnswer::None,
        Some("optional") => TextAnswer::Optional,
        Some("required") => TextAnswer::Required,
        Some(t) => {
            return Err(usage(format!(
                "--text is none, optional or required, not {t:?}"
            )));
        }
    };
    if options.is_empty() && text != TextAnswer::Required {
        return Err(usage(
            "a question without options needs a written answer; drop --text or give options",
        ));
    }
    let pr = match args.get("--pr") {
        None => None,
        Some(v) => Some(
            v.trim_start_matches('#')
                .parse::<u64>()
                .map_err(|_| usage(format!("--pr is a pull request number, not {v:?}")))?,
        ),
    };
    let refs = args
        .all("--ref")
        .into_iter()
        .map(|r| FileRef::parse(r).map_err(|e| usage(format!("--ref: {e:#}"))))
        .collect::<Result<Vec<_>>>()?;
    let wants_repo = args.get("--repo").is_some()
        || args.get("--repo-name").is_some()
        || pr.is_some()
        || !refs.is_empty();
    let context = if wants_repo {
        let repo = args.repo()?;
        for r in &refs {
            check_ref(&repo.path, r);
        }
        if let Some(n) = pr {
            backend::fetch_pull_request(&repo, n)
                .with_context(|| format!("pull request #{n} of {}/{}", repo.owner, repo.name))?;
        }
        Some(QuestionContext {
            host: repo.host,
            owner: repo.owner,
            name: repo.name,
            path: repo.path,
            pr,
            refs,
        })
    } else {
        None
    };
    let title = match args.get("--title") {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => body
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(100)
            .collect(),
    };
    let wait = args.flag("--wait");
    let limit = timeout(args)?;
    let note = args.get("--note").unwrap_or("").trim().to_string();
    let task = match args.get("--task").map(str::trim) {
        None => None,
        Some(t) => {
            let path =
                conversation::conversation_path(t).map_err(|e| usage(format!("--task: {e:#}")))?;
            if !path.exists() {
                return Err(usage(format!(
                    "--task: there is no conversation {t} (`ghvisualize-agent inbox --all` lists them)"
                )));
            }
            if matches!(conversation::load(&path), Ok(Some(c)) if c.status == ConvStatus::Draft) {
                return Err(usage(format!("--task: {t}: {}", Refusal::Draft)));
            }
            Some(t.to_string())
        }
    };
    let id = question::create(Question {
        title,
        body,
        note,
        task,
        asked_by: args.get("--from").unwrap_or("").trim().to_string(),
        options,
        multiple: args.flag("--multiple"),
        text,
        context,
        ..Question::default()
    })?;
    if !wait {
        if args.flag("--json") {
            println!("{}", serde_json::json!({ "id": id, "status": "pending" }));
        } else {
            println!(
                "Asked {id}. It is a task in the ghvisualize window now.\n\
                 Get the answer with: ghvisualize-agent answer {id} --wait"
            );
        }
        return Ok(());
    }
    eprintln!("Asked {id}; waiting for the answer in ghvisualize…");
    report(&id, true, limit, args.flag("--json"))
}

/// Warn about references that do not exist in the clone.
fn check_ref(clone: &str, r: &FileRef) {
    let file = Path::new(clone).join(&r.path);
    let Ok(text) = std::fs::read_to_string(&file) else {
        eprintln!(
            "warning: {} is not a file in {clone}; the question still refers to it",
            r.path
        );
        return;
    };
    let lines = text.lines().count() as u32;
    if r.line.is_some_and(|l| l > lines) {
        eprintln!(
            "warning: {} has {lines} lines; the reference is beyond its end",
            r.display()
        );
    }
}

fn answer(id: &str, args: &Args) -> Result<()> {
    report(id, args.flag("--wait"), timeout(args)?, args.flag("--json"))
}

/// Print a question's answer, waiting for it if asked to, and set the exit
/// status: 0 answered, 2 still pending, 3 declined, 4 withdrawn.
fn report(id: &str, wait: bool, limit: Option<Duration>, json: bool) -> Result<()> {
    let path = question::question_path(id).map_err(|e| usage(format!("{e:#}")))?;
    let started = Instant::now();
    let q = loop {
        let q = question::load(&path)?.ok_or_else(|| {
            anyhow!("there is no question {id} (`ghvisualize-agent questions --all` lists them)")
        })?;
        let timed_out = limit.is_some_and(|l| started.elapsed() >= l);
        if q.status != Status::Pending || !wait || timed_out {
            break q;
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    set_exit_status(match q.status {
        Status::Answered => 0,
        Status::Pending => EXIT_PENDING,
        Status::Declined => EXIT_DECLINED,
        Status::Withdrawn => EXIT_WITHDRAWN,
    });
    if json {
        println!("{}", serde_json::to_string_pretty(&q)?);
    } else {
        print!("{}", describe(&q, true));
    }
    Ok(())
}

fn withdraw(id: &str) -> Result<()> {
    let path = question::question_path(id).map_err(|e| usage(format!("{e:#}")))?;
    if !path.exists() {
        return Err(anyhow!("there is no question {id}"));
    }
    question::update(&path, |q| {
        if q.status != Status::Pending {
            return Err(anyhow!(
                "{id} is already {}; nothing to withdraw",
                q.status.name()
            ));
        }
        q.status = Status::Withdrawn;
        Ok(())
    })?;
    println!("Withdrew {id}.");
    Ok(())
}

fn list(args: &Args) -> Result<()> {
    let all = args.flag("--all");
    let qs: Vec<Question> = question::list()
        .into_iter()
        .map(|(_, q)| q)
        .filter(|q| all || q.status == Status::Pending)
        .collect();
    if args.flag("--json") {
        println!("{}", serde_json::to_string_pretty(&qs)?);
        return Ok(());
    }
    if qs.is_empty() {
        println!(
            "{}",
            if all {
                "No questions."
            } else {
                "No open questions (--all lists answered ones too)."
            }
        );
    }
    for q in &qs {
        print!("{}", describe(q, false));
    }
    Ok(())
}

/// A question as text; with `full`, its whole text, options and answer.
fn describe(q: &Question, full: bool) -> String {
    let mut out = String::new();
    let asked = parse_utc_timestamp(&q.created_at)
        .map(info::ago)
        .unwrap_or_default();
    let by = if q.asked_by.is_empty() {
        String::new()
    } else {
        format!(" by {}", q.asked_by)
    };
    let _ = writeln!(out, "{} [{}] {}", q.id, q.status.name(), q.title);
    let _ = writeln!(out, "    asked {asked}{by}");
    if let Some(c) = &q.context {
        let mut about = format!("{}/{}", c.owner, c.name);
        if let Some(n) = c.pr {
            let _ = write!(about, " #{n}");
        }
        for r in &c.refs {
            let _ = write!(about, " {}", r.display());
        }
        let _ = writeln!(out, "    about {about}");
    }
    if let Some(t) = &q.task {
        let _ = writeln!(out, "    part of {t}");
    }
    if full {
        for l in q.body.lines() {
            let _ = writeln!(out, "    | {l}");
        }
        if !q.note.is_empty() {
            let _ = writeln!(out, "    your note:");
            for l in q.note.lines() {
                let _ = writeln!(out, "        {l}");
            }
        }
        for o in &q.options {
            let d = if o.description.is_empty() {
                String::new()
            } else {
                format!(": {}", o.description)
            };
            let _ = writeln!(out, "    option: {}{d}", o.label);
        }
    }
    if let Some(a) = &q.answer {
        if !a.choices.is_empty() {
            let _ = writeln!(out, "    chosen: {}", a.choices.join(", "));
        }
        if !a.text.is_empty() {
            let label = if q.status == Status::Declined {
                "reason"
            } else {
                "text"
            };
            let _ = writeln!(out, "    {label}:");
            for l in a.text.lines() {
                let _ = writeln!(out, "        {l}");
            }
        }
        let _ = writeln!(out, "    {} at {}", q.status.name(), a.at);
    } else if q.status == Status::Pending && full {
        let _ = writeln!(out, "    waiting for an answer");
    }
    out
}
