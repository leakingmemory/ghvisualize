//! The `inbox`, `read` and `reply` commands: conversations the user starts
//! from the ghvisualize window, for agents to answer.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use ghvisualize::conversation::{self, Author, ConvStatus, Conversation};
use ghvisualize::model::parse_utc_timestamp;

use super::{Args, UsageError, info, set_exit_status};

/// `inbox` found nothing (also when --wait timed out).
const EXIT_EMPTY: u8 = 2;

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
            reply(id, &body, args.get("--from").unwrap_or(""))
        }
        _ => unreachable!(),
    }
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
    let started = Instant::now();
    let found: Vec<Conversation> = loop {
        let found: Vec<Conversation> = conversation::list()
            .into_iter()
            .map(|(_, c)| c)
            .filter(|c| c.is_for(agent) && (all || c.waiting_for_agent()))
            .collect();
        let timed_out = limit.is_some_and(|l| started.elapsed() >= l);
        if !found.is_empty() || !wait || timed_out {
            break found;
        }
        std::thread::sleep(Duration::from_secs(1));
    };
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

fn read(id: &str, json: bool) -> Result<()> {
    let path = conversation::conversation_path(id).map_err(|e| usage(format!("{e:#}")))?;
    let mut c = conversation::load(&path)?.ok_or_else(|| {
        anyhow!("there is no conversation {id} (`ghvisualize-agent inbox --all` lists them)")
    })?;
    // The user sees that an agent has read the message.
    if c.status == ConvStatus::Open && c.mark_seen() {
        conversation::save(&path, &mut c)?;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&c)?);
    } else {
        print!("{}", describe(&c, true));
    }
    Ok(())
}

fn reply(id: &str, body: &str, from: &str) -> Result<()> {
    let path = conversation::conversation_path(id).map_err(|e| usage(format!("{e:#}")))?;
    let mut c =
        conversation::load(&path)?.ok_or_else(|| anyhow!("there is no conversation {id}"))?;
    if c.status == ConvStatus::Dismissed {
        return Err(anyhow!("the user dismissed {id}; it takes no more replies"));
    }
    c.mark_seen();
    c.add(Author::Agent, from, body);
    conversation::save(&path, &mut c)?;
    println!("Replied in {id}. The user sees it as a task in the ghvisualize window.");
    Ok(())
}

fn ago(at: &str) -> String {
    parse_utc_timestamp(at).map(info::ago).unwrap_or_default()
}

/// A conversation as text: every message with `full`, else the last one.
fn describe(c: &Conversation, full: bool) -> String {
    let mut out = String::new();
    let state = match (c.status, c.waiting_for_agent()) {
        (ConvStatus::Dismissed, _) => "dismissed",
        (_, true) => "waiting for an agent",
        _ => "waiting for the user",
    };
    let _ = writeln!(out, "{} [{state}] {}", c.id, c.title);
    let mut meta = format!("    started {}", ago(&c.created_at));
    if !c.to.is_empty() {
        let _ = write!(meta, " for {}", c.to);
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
        let _ = writeln!(out, "    --- {who}, {}:", ago(&m.at));
        for l in m.body.lines() {
            let _ = writeln!(out, "    {l}");
        }
    }
    out
}
