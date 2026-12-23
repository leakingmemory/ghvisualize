// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Conversations the user starts with an agent from the ghvisualize window:
//! a question (the agent replies) or a task (the agent reports when it is
//! done). Agents find them with `ghvisualize-agent inbox`, take one with
//! `take` (only one agent can), and reply or report; that is a task for the
//! user, who asks further or dismisses the conversation. Each conversation is
//! a JSON file, changed only under its lock (see [`update`]).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::agent::{data_dir, now_utc, with_lock, write_atomic};
use crate::question::QuestionContext;

pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    pub version: u32,
    /// "t1", "t2", …
    pub id: String,
    /// A short headline (the first line of the first message by default).
    pub title: String,
    /// The agent it is meant for (its --from name); empty for any agent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub to: String,
    /// The repository, pull request and files it is about, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<QuestionContext>,
    #[serde(default)]
    pub kind: ConvKind,
    /// The agent that took it (see `take`); it alone replies or reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_by: Option<Taken>,
    pub messages: Vec<Message>,
    #[serde(default)]
    pub status: ConvStatus,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConvStatus {
    #[default]
    Open,
    /// The user closed it; agents leave it alone.
    Dismissed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConvKind {
    /// The user expects a reply.
    #[default]
    Question,
    /// The user expects the agent to do something and report when done.
    Task,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    pub name: String,
    pub at: String,
}

/// How an agent's report on a task ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Report {
    Done,
    Failed,
}

/// Why an agent may not act on a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Another agent took it.
    TakenBy(String),
    Dismissed,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Refusal::TakenBy(n) => write!(f, "{n} has taken it"),
            Refusal::Dismissed => f.write_str("the user dismissed it"),
        }
    }
}

impl std::error::Error for Refusal {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Author {
    User,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub from: Author,
    /// The agent's name, for agent messages.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub body: String,
    pub at: String,
    /// When an agent read this (user) message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<String>,
    /// For an agent's report on a task: how it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
    /// Files the user attached, as full paths. The files stay where they are;
    /// an agent reads them from there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}

impl Conversation {
    pub fn last(&self) -> Option<&Message> {
        self.messages.last()
    }

    /// Open, and the user spoke last: an agent should reply.
    pub fn waiting_for_agent(&self) -> bool {
        self.status == ConvStatus::Open && self.last().is_some_and(|m| m.from == Author::User)
    }

    /// Open, and an agent replied last: the user's turn.
    pub fn waiting_for_user(&self) -> bool {
        self.status == ConvStatus::Open && self.last().is_some_and(|m| m.from == Author::Agent)
    }

    /// Meant for this agent (or for any agent).
    pub fn is_for(&self, agent: Option<&str>) -> bool {
        match agent {
            None => true,
            Some(a) => self.to.is_empty() || self.to.eq_ignore_ascii_case(a),
        }
    }

    pub fn add(&mut self, from: Author, name: &str, body: &str) {
        self.messages.push(Message {
            from,
            name: name.trim().to_string(),
            body: body.trim().to_string(),
            at: now_utc(),
            seen_at: None,
            report: None,
            attachments: Vec::new(),
        });
    }

    /// Add a user message with files attached (full paths).
    pub fn add_with_files(&mut self, body: &str, attachments: &[String]) {
        self.add(Author::User, "", body);
        self.messages.last_mut().expect("just added").attachments = attachments.to_vec();
    }

    /// The report that ends the conversation's current turn, if the last
    /// message is one.
    pub fn report(&self) -> Option<Report> {
        self.last()
            .filter(|m| m.from == Author::Agent)
            .and_then(|m| m.report)
    }

    /// Whether `agent` may act on it: not dismissed, and not taken by
    /// another agent.
    pub fn check_agent(&self, agent: &str) -> Result<(), Refusal> {
        if self.status == ConvStatus::Dismissed {
            return Err(Refusal::Dismissed);
        }
        match &self.taken_by {
            Some(t) if !t.name.eq_ignore_ascii_case(agent.trim()) => {
                Err(Refusal::TakenBy(t.name.clone()))
            }
            _ => Ok(()),
        }
    }

    /// Take it for `agent`. Returns false when the agent already had it.
    /// Call inside [`update`] so that two agents cannot both succeed.
    pub fn take(&mut self, agent: &str) -> Result<bool, Refusal> {
        self.check_agent(agent)?;
        if self.taken_by.is_some() {
            return Ok(false);
        }
        self.taken_by = Some(Taken {
            name: agent.trim().to_string(),
            at: now_utc(),
        });
        Ok(true)
    }

    /// Mark the user's unread messages as seen by an agent. Returns true
    /// when something changed.
    pub fn mark_seen(&mut self) -> bool {
        let mut changed = false;
        for m in &mut self.messages {
            if m.from == Author::User && m.seen_at.is_none() {
                m.seen_at = Some(now_utc());
                changed = true;
            }
        }
        changed
    }
}

/// Where conversations are kept. `GHVISUALIZE_CONVERSATIONS_DIR` overrides
/// it.
pub fn conversations_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("GHVISUALIZE_CONVERSATIONS_DIR") {
        return Some(PathBuf::from(d));
    }
    data_dir().map(|d| d.join("conversations"))
}

pub fn conversation_path(id: &str) -> Result<PathBuf> {
    conversation_path_in(
        &conversations_dir().context("no data directory for conversations")?,
        id,
    )
}

/// The file of conversation `id` in `dir`; fails unless `id` is a
/// conversation id.
pub fn conversation_path_in(dir: &Path, id: &str) -> Result<PathBuf> {
    if !id.starts_with('t') || id.len() < 2 || !id[1..].chars().all(|c| c.is_ascii_digit()) {
        bail!("{id:?} is not a conversation id (t1, t2, …)");
    }
    Ok(dir.join(format!("{id}.json")))
}

pub fn load(path: &Path) -> Result<Option<Conversation>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let c: Conversation =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(c))
}

pub fn save(path: &Path, c: &mut Conversation) -> Result<()> {
    c.version = FORMAT_VERSION;
    write_atomic(path, serde_json::to_string_pretty(c)?.as_bytes())
}

/// Load, change and save a conversation under its lock, so concurrent
/// changes (several agents, the app) are never lost and a `take` has exactly
/// one winner. `f`'s result is returned; the file is saved only when `f`
/// succeeds.
pub fn update<T>(path: &Path, f: impl FnOnce(&mut Conversation) -> Result<T>) -> Result<T> {
    with_lock(path, || {
        let mut c = load(path)?.with_context(|| format!("{} does not exist", path.display()))?;
        let out = f(&mut c)?;
        save(path, &mut c)?;
        Ok(out)
    })
}

/// Start a conversation with the user's first message; returns its id.
pub fn create(
    kind: ConvKind,
    title: &str,
    to: &str,
    context: Option<QuestionContext>,
    first: &str,
    attachments: &[String],
) -> Result<String> {
    let dir = conversations_dir().context("no data directory for conversations")?;
    create_in(&dir, kind, title, to, context, first, attachments)
}

/// [`create`] in `dir`.
pub fn create_in(
    dir: &Path,
    kind: ConvKind,
    title: &str,
    to: &str,
    context: Option<QuestionContext>,
    first: &str,
    attachments: &[String],
) -> Result<String> {
    if first.trim().is_empty() {
        bail!("the message is empty");
    }
    let last = list_in(dir)
        .iter()
        .filter_map(|(_, c)| c.id[1..].parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    let (id, path) = crate::agent::claim_numbered_file(dir, "t", last)?;
    let title = match title.trim() {
        "" => first
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(100)
            .collect(),
        t => t.to_string(),
    };
    let mut c = Conversation {
        id: id.clone(),
        title,
        to: to.trim().to_string(),
        context,
        kind,
        created_at: now_utc(),
        ..Conversation::default()
    };
    c.add_with_files(first, attachments);
    save(&path, &mut c)?;
    Ok(id)
}

/// Every conversation, oldest first.
pub fn list() -> Vec<(PathBuf, Conversation)> {
    conversations_dir().map(|d| list_in(&d)).unwrap_or_default()
}

/// Every conversation in `dir`, oldest first.
pub fn list_in(dir: &Path) -> Vec<(PathBuf, Conversation)> {
    let mut out: Vec<(PathBuf, Conversation)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "json")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| conversation_path(s).is_ok())
        })
        // A file that is still being created is empty; skip it.
        .filter_map(|p| load(&p).ok().flatten().map(|c| (p, c)))
        .collect();
    out.sort_by_key(|(_, c)| c.id[1..].parse::<u64>().unwrap_or(0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachments_are_kept_and_optional() {
        let mut c = Conversation::default();
        c.add_with_files("See this", &["/home/u/Pictures/shot.png".to_string()]);
        c.add(Author::Agent, "bot", "Seen.");
        let json = serde_json::to_string(&c).unwrap();
        // Messages without files leave the field out.
        assert_eq!(json.matches("\"attachments\"").count(), 1);
        let back: Conversation = serde_json::from_str(&json).unwrap();
        assert_eq!(back.messages[0].attachments, ["/home/u/Pictures/shot.png"]);
        assert!(back.messages[1].attachments.is_empty());
        // Files written before attachments existed still load.
        let old: Message =
            serde_json::from_str(r#"{"from":"user","body":"hi","at":"2026-01-01T00:00:00Z"}"#)
                .unwrap();
        assert!(old.attachments.is_empty());
    }

    #[test]
    fn takes_turns() {
        let mut c = Conversation::default();
        c.add(Author::User, "", " What does q3 block on? ");
        assert!(c.waiting_for_agent() && !c.waiting_for_user());
        assert_eq!(c.messages[0].body, "What does q3 block on?");
        assert!(c.mark_seen());
        assert!(!c.mark_seen());
        c.add(Author::Agent, "bot", "The lock.");
        assert!(c.waiting_for_user() && !c.waiting_for_agent());
        c.add(Author::User, "", "Why?");
        assert!(c.waiting_for_agent());
        c.status = ConvStatus::Dismissed;
        assert!(!c.waiting_for_agent() && !c.waiting_for_user());

        assert!(c.is_for(None) && c.is_for(Some("bot")));
        c.to = "Bot".into();
        assert!(c.is_for(Some("bot")) && !c.is_for(Some("other")));
    }

    #[test]
    fn one_agent_takes_it() {
        let mut c = Conversation {
            kind: ConvKind::Task,
            ..Conversation::default()
        };
        c.add(Author::User, "", "Do it");
        assert_eq!(c.take("a"), Ok(true));
        assert_eq!(c.take("A"), Ok(false));
        assert_eq!(c.take("b"), Err(Refusal::TakenBy("a".into())));
        assert!(c.check_agent("b").is_err() && c.check_agent("a").is_ok());
        c.add(Author::Agent, "a", "Done.");
        c.messages.last_mut().unwrap().report = Some(Report::Done);
        assert_eq!(c.report(), Some(Report::Done));
        assert!(c.waiting_for_user());
        c.add(Author::User, "", "Also this");
        assert_eq!(c.report(), None);
        c.status = ConvStatus::Dismissed;
        assert_eq!(c.check_agent("a"), Err(Refusal::Dismissed));
    }

    /// Many threads race to take the same conversation through `update`:
    /// exactly one wins and no change is lost.
    #[test]
    fn take_is_safe_under_contention() {
        let dir = std::env::temp_dir().join(format!("ghvisualize-race-{}", std::process::id()));
        let path = dir.join("t1.json");
        let mut c = Conversation {
            id: "t1".into(),
            ..Conversation::default()
        };
        c.add(Author::User, "", "go");
        save(&path, &mut c).unwrap();
        let winners: Vec<bool> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..16)
                .map(|i| {
                    let path = path.clone();
                    s.spawn(move || {
                        update(&path, |c| {
                            // Every agent also leaves a note: none may be lost.
                            c.add(Author::Agent, &format!("agent{i}"), "here");
                            Ok(c.take(&format!("agent{i}")).is_ok_and(|new| new))
                        })
                        .unwrap()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(winners.iter().filter(|w| **w).count(), 1);
        let c = load(&path).unwrap().unwrap();
        assert_eq!(c.messages.len(), 17);
        assert!(!path.with_extension("lock").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lists_conversations() {
        let dir = std::env::temp_dir().join(format!("ghvisualize-t-{}", std::process::id()));
        for id in ["t2", "t10", "t1"] {
            let mut c = Conversation {
                id: id.into(),
                ..Conversation::default()
            };
            save(&dir.join(format!("{id}.json")), &mut c).unwrap();
        }
        // Reserved but not written yet: skipped.
        std::fs::write(dir.join("t11.json"), "").unwrap();
        let ids: Vec<String> = list_in(&dir).into_iter().map(|(_, c)| c.id).collect();
        assert_eq!(ids, vec!["t1", "t2", "t10"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
