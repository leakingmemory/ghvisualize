// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Which agents serve the inbox: every `ghvisualize-agent inbox --from NAME`
//! records a heartbeat for NAME, and `take`, `reply` and `done` record what
//! the agent did last. An agent counts as active for 20 minutes after its
//! last poll. One small JSON file per agent.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::{data_dir, now_utc, write_atomic};
use crate::model::parse_utc_timestamp;

/// How long an agent counts as active after it last polled.
pub const ACTIVE_FOR_SECS: i64 = 20 * 60;
/// While `inbox --wait` blocks it refreshes the heartbeat this often; a
/// "waiting" flag older than twice this is stale (the wait was killed).
pub const WAIT_REFRESH_SECS: i64 = 30;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    /// The name the agent gives with --from.
    pub name: String,
    /// The last `inbox` poll (or refresh while waiting).
    pub last_poll: String,
    /// The agent is blocked in `inbox --wait` right now.
    #[serde(default)]
    pub waiting: bool,
    /// The last thing it did besides polling, e.g. "done t5".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_action: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_action_at: String,
    /// Where it runs from: its working directory and process id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default)]
    pub pid: u32,
}

impl Presence {
    fn age(&self, now: i64) -> Option<i64> {
        parse_utc_timestamp(&self.last_poll).map(|t| now - t)
    }

    /// Polled within the last 20 minutes.
    pub fn is_active(&self, now: i64) -> bool {
        self.age(now).is_some_and(|a| a <= ACTIVE_FOR_SECS)
    }

    /// Blocked in `inbox --wait`, with a fresh heartbeat.
    pub fn is_waiting(&self, now: i64) -> bool {
        self.waiting && self.age(now).is_some_and(|a| a <= 2 * WAIT_REFRESH_SECS)
    }
}

/// Where presence files are kept. `GHVISUALIZE_AGENTS_DIR` overrides it.
pub fn agents_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("GHVISUALIZE_AGENTS_DIR") {
        return Some(PathBuf::from(d));
    }
    data_dir().map(|d| d.join("agents"))
}

/// A file name for an agent name: letters, digits, '-', '_' and '.' kept
/// (lower case, since names match case-insensitively), anything else '_'.
fn file_name(name: &str) -> String {
    let mut s: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s.starts_with('.') {
        s.insert(0, '_');
    }
    s.truncate(100);
    format!("{s}.json")
}

fn path_of(name: &str) -> Result<PathBuf> {
    Ok(agents_dir()
        .context("no data directory for agents")?
        .join(file_name(name)))
}

fn load(path: &Path) -> Option<Presence> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Record a poll by `name` (and whether it is now blocked waiting).
pub fn record_poll(name: &str, waiting: bool) -> Result<()> {
    let path = path_of(name)?;
    let mut p = load(&path).unwrap_or_default();
    p.name = name.trim().to_string();
    p.last_poll = now_utc();
    p.waiting = waiting;
    p.pid = std::process::id();
    p.cwd = std::env::current_dir()
        .map(|d| d.display().to_string())
        .unwrap_or_default();
    write_atomic(&path, serde_json::to_string_pretty(&p)?.as_bytes())
}

/// Record what `name` did, e.g. "took t5". Does not count as a poll.
pub fn record_action(name: &str, action: &str) -> Result<()> {
    let path = path_of(name)?;
    let mut p = load(&path).unwrap_or_default();
    if p.name.is_empty() {
        p.name = name.trim().to_string();
    }
    p.last_action = action.to_string();
    p.last_action_at = now_utc();
    write_atomic(&path, serde_json::to_string_pretty(&p)?.as_bytes())
}

/// Every agent that ever polled, most recent first.
pub fn list() -> Vec<Presence> {
    let Some(dir) = agents_dir() else {
        return Vec::new();
    };
    let mut out: Vec<Presence> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| load(&p))
        .filter(|p| !p.name.is_empty())
        .collect();
    out.sort_by(|a, b| b.last_poll.cmp(&a.last_poll));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_files_safely() {
        assert_eq!(file_name("Claude"), "claude.json");
        assert_eq!(file_name("../etc/x"), "_.._etc_x.json");
        assert_eq!(file_name("release bot"), "release_bot.json");
        assert_eq!(file_name(""), "_.json");
    }

    #[test]
    fn counts_as_active_for_twenty_minutes() {
        let now = parse_utc_timestamp("2026-12-17T12:00:00Z").unwrap();
        let p = |t: &str, waiting| Presence {
            name: "a".into(),
            last_poll: t.into(),
            waiting,
            ..Presence::default()
        };
        assert!(p("2026-12-17T11:40:00Z", false).is_active(now));
        assert!(!p("2026-12-17T11:39:59Z", false).is_active(now));
        assert!(p("2026-12-17T11:59:31Z", true).is_waiting(now));
        // A wait whose heartbeat stopped (killed) is not waiting any more.
        assert!(!p("2026-12-17T11:58:00Z", true).is_waiting(now));
        assert!(!p("2026-12-17T11:59:50Z", false).is_waiting(now));
        assert!(!p("garbage", false).is_active(now));
    }
}
