// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Conversations the user starts with an agent from the ghvisualize window:
//! a question (the agent replies) or a task (the agent reports when it is
//! done). Agents find them with `ghvisualize-agent inbox`, take one with
//! `take` (only one agent can), and reply or report; that is a task for the
//! user, who asks further or dismisses the conversation. Each conversation is
//! a JSON file, changed only under its lock (see [`update`]).
//!
//! A conversation can start as a draft, which only the user sees until they
//! send it. What serves agents never gets one: [`list`] leaves drafts out and
//! [`update`] refuses them. The app and the sync with the user's phones
//! (`phone_drafts.rs`) use [`drafts_in`], [`update_draft`], [`activate`] and
//! [`delete_draft`]; a change names the version it was made to
//! ([`Conversation::rev`]), so that it never overwrites or sends another one.
//! Versions from before drafts cannot read the status "draft", so they skip
//! the file when listing and refuse to change it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
    /// The phone's request that started it, or last changed it as a draft:
    /// the same request again is not carried out twice (`phone_drafts.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConvStatus {
    #[default]
    Open,
    /// The user closed it; agents leave it alone.
    Dismissed,
    /// Written but not sent: only the user sees it, until [`activate`].
    Draft,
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
    /// The user has not sent it.
    Draft,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Refusal::TakenBy(n) => write!(f, "{n} has taken it"),
            Refusal::Dismissed => f.write_str("the user dismissed it"),
            Refusal::Draft => {
                f.write_str("it is a draft the user has not sent yet, so agents cannot use it")
            }
        }
    }
}

impl std::error::Error for Refusal {}

/// Why a draft was not changed, sent or deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftError {
    /// It says something else than the version the change was made to.
    Changed,
    Sent,
    Deleted,
}

impl std::fmt::Display for DraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            DraftError::Changed => "the draft was changed meanwhile",
            DraftError::Sent => "the draft was sent meanwhile",
            DraftError::Deleted => "the draft was deleted meanwhile",
        })
    }
}

impl std::error::Error for DraftError {}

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

/// The title of a conversation without one: the first line of its message.
pub fn default_title(message: &str) -> String {
    message
        .trim()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(100)
        .collect()
}

impl Conversation {
    /// A conversation with the user's first message, to be stored with
    /// [`add_new`] or [`Self::rewrite`].
    pub fn compose(
        kind: ConvKind,
        title: &str,
        to: &str,
        context: Option<QuestionContext>,
        first: &str,
        attachments: &[String],
    ) -> Result<Self> {
        if first.trim().is_empty() {
            bail!("the message is empty");
        }
        let title = match title.trim() {
            "" => default_title(first),
            t => t.to_string(),
        };
        let mut c = Conversation {
            title,
            to: to.trim().to_string(),
            context,
            kind,
            created_at: now_utc(),
            ..Conversation::default()
        };
        c.add_with_files(first, attachments);
        Ok(c)
    }

    /// Replace a draft's contents with `new`; it stays the same draft.
    pub fn rewrite(&mut self, new: Conversation) {
        *self = Conversation {
            id: std::mem::take(&mut self.id),
            created_at: std::mem::take(&mut self.created_at),
            request: self.request.take(),
            status: ConvStatus::Draft,
            ..new
        };
    }

    /// Change a draft's kind and text, keeping the rest. A title taken from
    /// the text follows it.
    pub fn edit(&mut self, kind: ConvKind, text: &str) {
        let text = text.trim();
        self.kind = kind;
        let Some(m) = self.messages.last_mut() else {
            self.add(Author::User, "", text);
            return;
        };
        if self.title == default_title(&m.body) {
            self.title = default_title(text);
        }
        m.body = text.to_string();
        m.at = now_utc();
    }

    /// Identifies what a draft says: its kind, title, text and the rest, but
    /// not when it was written.
    pub fn rev(&self) -> String {
        let messages: Vec<_> = self
            .messages
            .iter()
            .map(|m| (&m.body, &m.attachments))
            .collect();
        let content = (self.kind, &self.title, &self.to, &self.context, messages);
        let json = serde_json::to_vec(&content).expect("plain data serializes");
        Sha256::digest(&json)
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Send a draft. It counts as started now, whenever it was written.
    pub fn activate(&mut self) {
        let now = now_utc();
        self.status = ConvStatus::Open;
        for m in &mut self.messages {
            m.at = now.clone();
        }
        self.created_at = now;
    }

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

    /// Whether `agent` may act on it: not dismissed, not a draft, and not
    /// taken by another agent.
    pub fn check_agent(&self, agent: &str) -> Result<(), Refusal> {
        match self.status {
            ConvStatus::Open => {}
            ConvStatus::Dismissed => return Err(Refusal::Dismissed),
            ConvStatus::Draft => return Err(Refusal::Draft),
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
/// succeeds. A draft fails with [`Refusal::Draft`] before `f` sees it.
pub fn update<T>(path: &Path, f: impl FnOnce(&mut Conversation) -> Result<T>) -> Result<T> {
    with_lock(path, || {
        let mut c = load_existing(path)?;
        if c.status == ConvStatus::Draft {
            return Err(anyhow::Error::new(Refusal::Draft));
        }
        let out = f(&mut c)?;
        save(path, &mut c)?;
        Ok(out)
    })
}

/// [`update`] for a draft: `rev` is the version ([`Conversation::rev`]) the
/// change was made to. Fails with a [`DraftError`] when the draft is another
/// one now, or none any more. For the user's own window and phones only:
/// agents must not see drafts.
pub fn update_draft<T>(
    path: &Path,
    rev: &str,
    f: impl FnOnce(&mut Conversation) -> Result<T>,
) -> Result<T> {
    with_lock(path, || {
        let mut c = load_draft(path, rev)?;
        let out = f(&mut c)?;
        save(path, &mut c)?;
        Ok(out)
    })
}

/// Send a draft (its version `rev`) to the agents: from now on it is like a
/// conversation that was just started.
pub fn activate(path: &Path, rev: &str) -> Result<()> {
    update_draft(path, rev, |c| {
        c.activate();
        Ok(())
    })
}

/// Delete the file of a draft (its version `rev`). (Dismissing it instead
/// would show agents its text in `inbox --all`.)
pub fn delete_draft(path: &Path, rev: &str) -> Result<()> {
    with_lock(path, || {
        load_draft(path, rev)?;
        std::fs::remove_file(path).with_context(|| format!("deleting {}", path.display()))
    })
}

fn load_existing(path: &Path) -> Result<Conversation> {
    load(path)?.with_context(|| format!("{} does not exist", path.display()))
}

fn load_draft(path: &Path, rev: &str) -> Result<Conversation> {
    let Some(c) = load(path)? else {
        bail!(DraftError::Deleted);
    };
    if c.status != ConvStatus::Draft {
        bail!(DraftError::Sent);
    }
    if c.rev() != rev {
        bail!(DraftError::Changed);
    }
    Ok(c)
}

/// Start a conversation in `dir` with the user's first message; returns its
/// id.
pub fn create_in(
    dir: &Path,
    kind: ConvKind,
    title: &str,
    to: &str,
    context: Option<QuestionContext>,
    first: &str,
    attachments: &[String],
) -> Result<String> {
    add_new(
        dir,
        Conversation::compose(kind, title, to, context, first, attachments)?,
    )
}

/// Store a new conversation (or draft) in `dir` under the next free id;
/// returns the id.
pub fn add_new(dir: &Path, mut c: Conversation) -> Result<String> {
    let last = read_all(dir)
        .iter()
        .map(|(_, c)| number(c))
        .max()
        .unwrap_or(0);
    let (id, path) = crate::agent::claim_numbered_file(dir, "t", last)?;
    c.id = id.clone();
    save(&path, &mut c)?;
    Ok(id)
}

/// Every conversation but the drafts, oldest first.
pub fn list() -> Vec<(PathBuf, Conversation)> {
    conversations_dir().map(|d| list_in(&d)).unwrap_or_default()
}

/// Every conversation in `dir` but the drafts, oldest first. A draft that
/// was sent counts from then, though its id is from when it was written.
pub fn list_in(dir: &Path) -> Vec<(PathBuf, Conversation)> {
    let mut out = read_all(dir);
    out.retain(|(_, c)| c.status != ConvStatus::Draft);
    out
}

/// The user's drafts in `dir`, oldest first; not for agents.
pub fn drafts_in(dir: &Path) -> Vec<(PathBuf, Conversation)> {
    let mut out = read_all(dir);
    out.retain(|(_, c)| c.status == ConvStatus::Draft);
    out
}

/// Whether a phone's `request` started or changed a conversation or draft in
/// `dir` already (see [`Conversation::request`]).
pub fn has_request(dir: &Path, request: &str) -> bool {
    read_all(dir)
        .iter()
        .any(|(_, c)| c.request.as_deref() == Some(request))
}

/// The number in a conversation's id.
fn number(c: &Conversation) -> u64 {
    c.id.get(1..).and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// Every conversation in `dir`, drafts too, by when it was started.
fn read_all(dir: &Path) -> Vec<(PathBuf, Conversation)> {
    let mut out: Vec<(PathBuf, Conversation)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "json")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| conversation_path_in(dir, s).is_ok())
        })
        // A file that is still being created is empty; skip it.
        .filter_map(|p| load(&p).ok().flatten().map(|c| (p, c)))
        .collect();
    out.sort_by(|(_, a), (_, b)| {
        (a.created_at.as_str(), number(a)).cmp(&(b.created_at.as_str(), number(b)))
    });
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

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ghvisualize-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A draft written long ago, and a conversation sent after that.
    fn draft_and_later_one(dir: &Path) -> PathBuf {
        let old = |mut c: Conversation, at: &str| {
            c.created_at = at.into();
            c.messages[0].at = at.into();
            c
        };
        let new = |text: &str| {
            Conversation::compose(ConvKind::Task, "", "", None, text, &["/a/shot.png".into()])
                .unwrap()
        };
        let mut draft = old(new("Later"), "2026-01-01T00:00:00Z");
        draft.status = ConvStatus::Draft;
        assert_eq!(add_new(dir, draft).unwrap(), "t1");
        assert_eq!(
            add_new(dir, old(new("Now"), "2026-02-01T00:00:00Z")).unwrap(),
            "t2"
        );
        dir.join("t1.json")
    }

    fn ids(list: Vec<(PathBuf, Conversation)>) -> Vec<String> {
        list.into_iter().map(|(_, c)| c.id).collect()
    }

    #[test]
    fn a_draft_is_listed_and_changed_only_as_a_draft() {
        let dir = scratch("draft-private");
        let path = draft_and_later_one(&dir);
        assert_eq!(ids(list_in(&dir)), ["t2"]);
        assert_eq!(ids(drafts_in(&dir)), ["t1"]);

        // Whatever wants to change conversations does not even see it.
        let before = std::fs::read(&path).unwrap();
        let e = update(&path, |_| -> Result<()> { panic!("saw the draft") }).unwrap_err();
        assert_eq!(e.downcast_ref::<Refusal>(), Some(&Refusal::Draft));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let mut c = load(&path).unwrap().unwrap();
        assert!(!c.waiting_for_agent() && !c.waiting_for_user());
        assert_eq!(c.take("a"), Err(Refusal::Draft));

        // And what was sent cannot be handled as a draft.
        let sent = dir.join("t2.json");
        let rev = rev_of(&sent);
        assert_eq!(why(update_draft(&sent, &rev, |_| Ok(()))), DraftError::Sent);
        assert_eq!(why(activate(&sent, &rev)), DraftError::Sent);
        assert_eq!(why(delete_draft(&sent, &rev)), DraftError::Sent);
        assert!(sent.exists());

        // Its id is not given to another one.
        std::fs::remove_file(&sent).unwrap();
        let next = create_in(&dir, ConvKind::Question, "", "", None, "Hi", &[]).unwrap();
        assert_eq!(next, "t2");

        let rev = rev_of(&path);
        delete_draft(&path, &rev).unwrap();
        assert!(!path.exists() && !path.with_extension("lock").exists());
        assert_eq!(why(activate(&path, &rev)), DraftError::Deleted);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn rev_of(path: &Path) -> String {
        load(path).unwrap().unwrap().rev()
    }

    fn why(r: Result<()>) -> DraftError {
        *r.unwrap_err().downcast_ref().expect("a DraftError")
    }

    #[test]
    fn a_change_to_another_version_of_a_draft_fails() {
        let dir = scratch("draft-rev");
        let path = draft_and_later_one(&dir);
        let old = rev_of(&path);
        // Saving it again with the same content is not a change.
        update_draft(&path, &old, |c| {
            c.edit(c.kind, "Later ");
            Ok(())
        })
        .unwrap();
        assert_eq!(rev_of(&path), old);

        update_draft(&path, &old, |c| {
            c.edit(ConvKind::Question, "Now?\nOr later?");
            Ok(())
        })
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        let saw = |_: &mut Conversation| -> Result<()> { panic!("saw another version") };
        assert_eq!(why(update_draft(&path, &old, saw)), DraftError::Changed);
        assert_eq!(why(activate(&path, &old)), DraftError::Changed);
        assert_eq!(why(delete_draft(&path, &old)), DraftError::Changed);
        assert_eq!(std::fs::read(&path).unwrap(), before);

        // Everything a draft says counts, when it was written does not.
        let c = load(&path).unwrap().unwrap();
        type Change = fn(&mut Conversation);
        let changes: [Change; 6] = [
            |c| c.kind = ConvKind::Task,
            |c| c.title.push('!'),
            |c| c.to = "bot".into(),
            |c| c.context = Some(QuestionContext::default()),
            |c| c.messages[0].body.push('!'),
            |c| c.messages[0].attachments.clear(),
        ];
        for change in changes {
            let mut d = c.clone();
            change(&mut d);
            assert_ne!(d.rev(), c.rev(), "{d:?}");
        }
        let mut d = c.clone();
        d.created_at = "2026-03-01T00:00:00Z".into();
        d.messages[0].at = d.created_at.clone();
        d.request = Some("r".into());
        assert_eq!(d.rev(), c.rev());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn editing_a_draft_keeps_the_rest_of_it() {
        let context = QuestionContext {
            owner: "o".into(),
            pr: Some(7),
            ..QuestionContext::default()
        };
        let files = ["/a/shot.png".to_string()];
        let new = |title: &str| {
            let context = Some(context.clone());
            Conversation::compose(ConvKind::Task, title, "bot", context, "Fix it\nNow", &files)
                .unwrap()
        };
        let mut c = new("");
        c.edit(ConvKind::Question, " What is\nwrong? ");
        // A title taken from the text follows it.
        assert_eq!((c.kind, c.title.as_str()), (ConvKind::Question, "What is"));
        assert_eq!((c.to.as_str(), &c.context), ("bot", &Some(context.clone())));
        assert_eq!(c.messages.len(), 1);
        assert_eq!(c.messages[0].body, "What is\nwrong?");
        assert_eq!(c.messages[0].attachments, files);
        let mut c = new("The build");
        c.edit(ConvKind::Task, "Look at the build");
        assert_eq!(c.title, "The build");
    }

    #[test]
    fn rewriting_a_draft_keeps_its_identity() {
        let dir = scratch("draft-rewrite");
        let path = draft_and_later_one(&dir);
        let new = Conversation::compose(
            ConvKind::Question,
            "",
            "bot",
            None,
            "\n  What now? \nMore",
            &[],
        )
        .unwrap();
        update_draft(&path, &rev_of(&path), |c| {
            c.rewrite(new);
            Ok(())
        })
        .unwrap();
        let c = load(&path).unwrap().unwrap();
        assert_eq!((c.id.as_str(), c.status), ("t1", ConvStatus::Draft));
        assert_eq!(c.created_at, "2026-01-01T00:00:00Z");
        assert_eq!((c.kind, c.to.as_str()), (ConvKind::Question, "bot"));
        assert_eq!(c.title, "What now? ");
        assert_eq!(c.messages.len(), 1);
        assert_eq!(c.messages[0].body, "What now? \nMore");
        assert!(c.messages[0].attachments.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_sent_draft_counts_from_when_it_was_sent() {
        let dir = scratch("draft-activate");
        let path = draft_and_later_one(&dir);
        let before = now_utc();
        activate(&path, &rev_of(&path)).unwrap();
        // After the one that was sent before it, despite its lower id.
        assert_eq!(ids(list_in(&dir)), ["t2", "t1"]);
        assert!(drafts_in(&dir).is_empty());
        let c = load(&path).unwrap().unwrap();
        assert!(c.waiting_for_agent());
        assert!(c.created_at >= before);
        assert_eq!(c.messages[0].at, c.created_at);
        assert_eq!(c.messages[0].body, "Later");
        assert_eq!(c.messages[0].attachments, ["/a/shot.png"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The conversation file as versions from before drafts read it (their
    /// types, as of 3320b86, without the fields that did not matter).
    #[test]
    fn versions_without_drafts_skip_them_and_read_sent_ones() {
        #[derive(Debug, Default, PartialEq, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        enum OldStatus {
            #[default]
            Open,
            Dismissed,
        }
        #[derive(Debug, Deserialize)]
        struct OldConversation {
            id: String,
            messages: Vec<Message>,
            #[serde(default)]
            status: OldStatus,
        }
        let dir = scratch("draft-old");
        let path = draft_and_later_one(&dir);
        let read =
            || serde_json::from_str::<OldConversation>(&std::fs::read_to_string(&path).unwrap());
        // Listing skips files that fail to load; changing one fails before
        // anything is written. The error does not show the text.
        let e = read().unwrap_err().to_string();
        assert!(e.contains("unknown variant `draft`"), "{e}");
        assert!(!e.contains("Later"), "{e}");
        activate(&path, &rev_of(&path)).unwrap();
        let c = read().unwrap();
        assert_eq!((c.id.as_str(), c.status), ("t1", OldStatus::Open));
        assert_eq!(c.messages[0].body, "Later");
        update(&path, |c| {
            c.status = ConvStatus::Dismissed;
            Ok(())
        })
        .unwrap();
        assert_eq!(read().unwrap().status, OldStatus::Dismissed);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
