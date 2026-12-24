// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! The `inbox`, `read`, `take`, `release`, `reply` and `done` commands:
//! conversations (questions and tasks) the user starts from the ghvisualize
//! window, for agents to answer or carry out.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use ghvisualize::conversation::{
    self, Author, ConvKind, ConvStatus, Conversation, Refusal, Report,
};
use ghvisualize::model::parse_utc_timestamp;
use ghvisualize::presence;

use super::{Args, UsageError, info, set_exit_status};

/// `inbox` found nothing (also when --wait timed out).
const EXIT_EMPTY: u8 = 2;
/// Another agent has taken the conversation.
const EXIT_TAKEN: u8 = 5;

fn usage(msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(UsageError(msg.into()))
}

pub fn run(cmd: &str, rest: &[String], args: &Args) -> Result<()> {
    match cmd {
        "inbox" => {
            if let Some(x) = rest.first() {
                return Err(usage(format!("unexpected argument {x:?}")));
            }
            args.only(&["--from", "--wait", "--timeout", "--all", "--json"])?;
            inbox(args)
        }
        "read" => {
            args.only(&["--json"])?;
            let [id] = rest else {
                return Err(usage("read needs one conversation id, such as t3"));
            };
            read(id, args.flag("--json"))
        }
        "reply" => {
            args.only(&["--body", "--body-file", "--from"])?;
            let [id] = rest else {
                return Err(usage("reply needs one conversation id, such as t3"));
            };
            let Some(body) = args.body()? else {
                return Err(usage("the reply goes in --body (or --body-file)"));
            };
            reply(id, &body, args.get("--from").unwrap_or("").trim(), None)
        }
        "done" => {
            args.only(&["--body", "--body-file", "--from", "--failed"])?;
            let [id] = rest else {
                return Err(usage("done needs one task id, such as t3"));
            };
            let body = args.body()?.unwrap_or_default();
            let report = if args.flag("--failed") {
                Report::Failed
            } else {
                Report::Done
            };
            reply(
                id,
                &body,
                args.get("--from").unwrap_or("").trim(),
                Some(report),
            )
        }
        "take" | "release" => {
            args.only(&["--from"])?;
            let [id] = rest else {
                return Err(usage(format!(
                    "{cmd} needs one conversation id, such as t3"
                )));
            };
            let Some(name) = args.get("--from").map(str::trim).filter(|n| !n.is_empty()) else {
                return Err(usage(format!("{cmd} needs your name in --from")));
            };
            if cmd == "take" {
                take(id, name)
            } else {
                release(id, name)
            }
        }
        "agents" => {
            if let Some(x) = rest.first() {
                return Err(usage(format!("unexpected argument {x:?}")));
            }
            args.only(&["--all", "--json"])?;
            agents(args.flag("--all"), args.flag("--json"))
        }
        _ => unreachable!(),
    }
}

fn agents(all: bool, json: bool) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let list: Vec<_> = presence::list()
        .into_iter()
        .filter(|p| all || p.is_active(now))
        .collect();
    let convs: Vec<Conversation> = conversation::list()
        .into_iter()
        .map(|(_, c)| c)
        .filter(|c| c.status == ConvStatus::Open)
        .collect();
    let taken = |name: &str| -> Vec<&Conversation> {
        convs
            .iter()
            .filter(|c| {
                c.taken_by
                    .as_ref()
                    .is_some_and(|t| t.name.eq_ignore_ascii_case(name))
            })
            .collect()
    };
    if json {
        let v: Vec<serde_json::Value> = list
            .iter()
            .map(|p| {
                let mut v = serde_json::to_value(p).unwrap_or_default();
                v["active"] = p.is_active(now).into();
                v["waiting"] = p.is_waiting(now).into();
                v["taken"] = taken(&p.name)
                    .iter()
                    .map(|c| serde_json::Value::from(c.id.clone()))
                    .collect();
                v
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    if list.is_empty() {
        println!(
            "{}",
            if all {
                "No agent has polled the inbox yet."
            } else {
                "No active agents (none polled in the last 20 minutes; --all lists every one)."
            }
        );
    }
    for p in &list {
        let state = if p.is_waiting(now) {
            "waiting in the inbox"
        } else if p.is_active(now) {
            "active"
        } else {
            "inactive"
        };
        println!("{} [{state}] last poll {}", p.name, ago(&p.last_poll));
        if !p.last_action.is_empty() {
            println!(
                "    last action: {} {}",
                p.last_action,
                ago(&p.last_action_at)
            );
        }
        for c in taken(&p.name) {
            let turn = if c.waiting_for_agent() {
                "working on it"
            } else {
                "waiting for the user"
            };
            println!("    has {} ({turn}): {}", c.id, c.title);
        }
        if !p.cwd.is_empty() {
            println!("    runs in {} (pid {})", p.cwd, p.pid);
        }
    }
    Ok(())
}

fn inbox(args: &Args) -> Result<()> {
    let agent = args.get("--from").map(str::trim).filter(|a| !a.is_empty());
    let all = args.flag("--all");
    let wait = args.flag("--wait");
    if all && wait {
        return Err(usage(
            "--wait waits for messages to answer; it does not go with --all",
        ));
    }
    let limit = match args.get("--timeout") {
        None => None,
        Some(_) if !wait => return Err(usage("--timeout needs --wait")),
        Some(v) => Some(Duration::from_secs(
            v.parse::<u64>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| usage(format!("--timeout is a number of seconds, not {v:?}")))?,
        )),
    };
    // Named agents show up in the ghvisualize window as active.
    let heartbeat = |waiting: bool| {
        if let Some(a) = agent {
            if let Err(e) = presence::record_poll(a, waiting) {
                eprintln!("warning: could not record the poll: {e:#}");
            }
        }
    };
    heartbeat(wait);
    let mut beat = Instant::now();
    let started = Instant::now();
    let found: Vec<Conversation> = loop {
        let found: Vec<Conversation> = conversation::list()
            .into_iter()
            .map(|(_, c)| c)
            .filter(|c| {
                c.is_for(agent)
                    && (all
                        || (c.waiting_for_agent()
                            // Those another agent took are not for this one.
                            && agent.is_none_or(|a| c.check_agent(a).is_ok())))
            })
            .collect();
        let timed_out = limit.is_some_and(|l| started.elapsed() >= l);
        if !found.is_empty() || !wait || timed_out {
            break found;
        }
        if beat.elapsed() >= Duration::from_secs(presence::WAIT_REFRESH_SECS as u64) {
            heartbeat(true);
            beat = Instant::now();
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    if wait {
        heartbeat(false);
    }
    set_exit_status(if found.is_empty() { EXIT_EMPTY } else { 0 });
    if args.flag("--json") {
        println!("{}", serde_json::to_string_pretty(&found)?);
        return Ok(());
    }
    if found.is_empty() {
        println!(
            "{}",
            if all {
                "No conversations."
            } else {
                "Nothing waits for a reply (--all lists every conversation)."
            }
        );
    }
    for c in &found {
        print!("{}", describe(c, false));
    }
    Ok(())
}

fn path_of(id: &str) -> Result<std::path::PathBuf> {
    conversation::conversation_path(id).map_err(|e| usage(format!("{e:#}")))
}

fn missing(id: &str) -> anyhow::Error {
    anyhow!("there is no conversation {id} (`ghvisualize-agent inbox --all` lists them)")
}

/// Turn a refusal into its exit status and message; other errors pass.
fn refused(id: &str, e: anyhow::Error) -> Result<()> {
    match e.downcast_ref::<Refusal>() {
        Some(r @ Refusal::TakenBy(_)) => {
            set_exit_status(EXIT_TAKEN);
            println!("{id}: {r}; leave it to them.");
            Ok(())
        }
        Some(r) => Err(anyhow!("{id}: {r}")),
        None => Err(e),
    }
}

fn read(id: &str, json: bool) -> Result<()> {
    let path = path_of(id)?;
    if !path.exists() {
        return Err(missing(id));
    }
    // The user sees that an agent has read the message.
    let c = match conversation::update(&path, |c| {
        if c.status == ConvStatus::Open {
            c.mark_seen();
        }
        Ok(c.clone())
    }) {
        Ok(c) => c,
        Err(e) => return refused(id, e),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&c)?);
    } else {
        print!("{}", describe(&c, true));
    }
    Ok(())
}

fn take(id: &str, name: &str) -> Result<()> {
    let path = path_of(id)?;
    if !path.exists() {
        return Err(missing(id));
    }
    match conversation::update(&path, |c| c.take(name).map_err(anyhow::Error::new)) {
        Ok(true) => {
            let _ = presence::record_action(name, &format!("took {id}"));
            println!("Took {id}. Reply or report with --from {name}.");
        }
        Ok(false) => println!("{id} was already yours."),
        Err(e) => return refused(id, e),
    }
    Ok(())
}

fn release(id: &str, name: &str) -> Result<()> {
    let path = path_of(id)?;
    if !path.exists() {
        return Err(missing(id));
    }
    let r = conversation::update(&path, |c| {
        c.check_agent(name).map_err(anyhow::Error::new)?;
        Ok(c.taken_by.take().is_some())
    });
    match r {
        Ok(true) => {
            let _ = presence::record_action(name, &format!("released {id}"));
            println!("Released {id}; other agents can take it.");
        }
        Ok(false) => println!("{id} was not taken."),
        Err(e) => return refused(id, e),
    }
    Ok(())
}

/// Reply, or report on a task (`report`), taking the conversation for `from`
/// when nobody has.
fn reply(id: &str, body: &str, from: &str, report: Option<Report>) -> Result<()> {
    let path = path_of(id)?;
    if !path.exists() {
        return Err(missing(id));
    }
    let r = conversation::update(&path, |c| {
        if report.is_some() && c.kind != ConvKind::Task {
            return Err(usage(format!(
                "{id} is a question, not a task; answer it with `reply`"
            )));
        }
        if from.is_empty() {
            if let Some(t) = &c.taken_by {
                return Err(usage(format!(
                    "{} has taken {id}; give your name in --from",
                    t.name
                )));
            }
            if c.status == ConvStatus::Dismissed {
                return Err(anyhow::Error::new(Refusal::Dismissed));
            }
        } else {
            c.take(from).map_err(anyhow::Error::new)?;
        }
        c.mark_seen();
        c.add(Author::Agent, from, body);
        c.messages.last_mut().expect("just added").report = report;
        Ok(())
    });
    if let Err(e) = r {
        return refused(id, e);
    }
    if !from.is_empty() {
        let action = match report {
            Some(Report::Done) => format!("reported {id} done"),
            Some(Report::Failed) => format!("reported {id} not done"),
            None => format!("replied in {id}"),
        };
        let _ = presence::record_action(from, &action);
    }
    match report {
        Some(Report::Done) => println!("Reported {id} as done."),
        Some(Report::Failed) => println!("Reported {id} as not done."),
        None => println!("Replied in {id}."),
    }
    println!("The user sees it as a task in the ghvisualize window.");
    Ok(())
}

fn ago(at: &str) -> String {
    parse_utc_timestamp(at).map(info::ago).unwrap_or_default()
}

/// A conversation as text: every message with `full`, else the last one.
fn describe(c: &Conversation, full: bool) -> String {
    let mut out = String::new();
    let state = match (c.status, c.waiting_for_agent(), c.report()) {
        (ConvStatus::Dismissed, _, _) => "dismissed",
        (_, true, _) => "waiting for an agent",
        (_, _, Some(Report::Done)) => "done, waiting for the user",
        (_, _, Some(Report::Failed)) => "not done, waiting for the user",
        _ => "waiting for the user",
    };
    let kind = match c.kind {
        ConvKind::Question => "question",
        ConvKind::Task => "task",
    };
    let _ = writeln!(out, "{} {kind} [{state}] {}", c.id, c.title);
    let mut meta = format!("    started {}", ago(&c.created_at));
    if !c.to.is_empty() {
        let _ = write!(meta, " for {}", c.to);
    }
    if let Some(t) = &c.taken_by {
        let _ = write!(meta, "; taken by {} {}", t.name, ago(&t.at));
    }
    let _ = writeln!(out, "{meta}");
    if let Some(ctx) = &c.context {
        let mut about = format!("{}/{}", ctx.owner, ctx.name);
        if !ctx.path.is_empty() {
            let _ = write!(about, " (clone {})", ctx.path);
        }
        if let Some(n) = ctx.pr {
            let _ = write!(about, " #{n}");
        }
        for r in &ctx.refs {
            let _ = write!(about, " {}", r.display());
        }
        let _ = writeln!(out, "    about {about}");
    }
    let shown: &[_] = if full {
        &c.messages
    } else {
        &c.messages[c.messages.len().saturating_sub(1)..]
    };
    for m in shown {
        let who = match m.from {
            Author::User => "user".to_string(),
            Author::Agent if m.name.is_empty() => "agent".to_string(),
            Author::Agent => format!("agent {}", m.name),
        };
        let who = match m.report {
            Some(Report::Done) => format!("{who} reports DONE"),
            Some(Report::Failed) => format!("{who} reports NOT DONE"),
            None => who,
        };
        let _ = writeln!(out, "    --- {who}, {}:", ago(&m.at));
        for l in m.body.lines() {
            let _ = writeln!(out, "    {l}");
        }
        for a in &m.attachments {
            let _ = writeln!(out, "    attached: {a}");
        }
    }
    if full {
        // Questions agents asked the user while working on it (ask --task).
        for (_, q) in ghvisualize::question::list()
            .into_iter()
            .filter(|(_, q)| q.task.as_deref() == Some(c.id.as_str()))
        {
            let answer = match (&q.answer, q.status.name()) {
                (Some(a), status) if !a.choices.is_empty() => {
                    format!("{status}: {}", a.choices.join(", "))
                }
                (Some(a), status) if !a.text.is_empty() => {
                    format!("{status}: {}", a.text.lines().next().unwrap_or(""))
                }
                (_, status) => status.to_string(),
            };
            let _ = writeln!(out, "    question {} ({answer}): {}", q.id, q.title);
        }
    }
    out
}
