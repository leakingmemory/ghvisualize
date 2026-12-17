//! Conversations the user starts with an agent from the ghvisualize window:
//! the user asks, an agent picks it up with `ghvisualize-agent inbox`, reads
//! it and replies; the reply is a task for the user, who asks further or
//! dismisses the conversation. Each conversation is a JSON file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::agent::{data_dir, now_utc, write_atomic};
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
        });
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
    if !id.starts_with('t') || id.len() < 2 || !id[1..].chars().all(|c| c.is_ascii_digit()) {
        bail!("{id:?} is not a conversation id (t1, t2, …)");
    }
    Ok(conversations_dir()
        .context("no data directory for conversations")?
        .join(format!("{id}.json")))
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

/// Start a conversation with the user's first message; returns its id.
pub fn create(
    title: &str,
    to: &str,
    context: Option<QuestionContext>,
    first: &str,
) -> Result<String> {
    if first.trim().is_empty() {
        bail!("the message is empty");
    }
    let dir = conversations_dir().context("no data directory for conversations")?;
    let last = list_in(&dir)
        .iter()
        .filter_map(|(_, c)| c.id[1..].parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    let (id, path) = crate::agent::claim_numbered_file(&dir, "t", last)?;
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
        created_at: now_utc(),
        ..Conversation::default()
    };
    c.add(Author::User, "", first);
    save(&path, &mut c)?;
    Ok(id)
}

/// Every conversation, oldest first.
pub fn list() -> Vec<(PathBuf, Conversation)> {
    conversations_dir().map(|d| list_in(&d)).unwrap_or_default()
}

fn list_in(dir: &Path) -> Vec<(PathBuf, Conversation)> {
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
