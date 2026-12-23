// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Claude Code plan usage (the 5-hour and weekly limits of a claude.ai Pro,
//! Max or Ultra subscription), as Claude Code passes it to its status line.
//!
//! Claude Code runs the `statusLine` command from its settings with JSON on
//! standard input; for subscribers, after the session's first response, it
//! holds `rate_limits.five_hour` and `rate_limits.seven_day` (and, behind a
//! Claude apps gateway, `spend_limit`), each with `used_percentage` (0–100)
//! and `resets_at` (Unix seconds). `ghvisualize-agent statusline` is that
//! command: it keeps only `rate_limits` in a small file, which the app
//! shows in its menu bar. Nothing else of the input is stored: no prompt,
//! transcript, path or model, and the session id only as a short hash.
//!
//! Several Claude Code sessions run the command, and each passes the limits
//! as of its own last response, so an idle session repeats old numbers. The
//! file therefore remembers, per session, what that session reported last:
//! a report is news only when one of its windows changed (a window that
//! merely disappeared, because its reset time passed, is not). News from a
//! session already heard from is taken as it is. A session's first report
//! may be old, so it only replaces a window of the same period when its
//! usage is not lower (usage only grows until the reset) or when it is of a
//! later period.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The file's name, in the directories of [`candidate_paths`].
pub const FILE_NAME: &str = "claude-limits.json";
/// Replaces the file's location (for tests, and unusual setups).
pub const FILE_ENV: &str = "GHVISUALIZE_CLAUDE_LIMITS_FILE";
/// The format written; readers ignore fields they do not know.
pub const FORMAT_VERSION: u32 = 1;
/// Data no session confirmed for this long is shown as stale: no Claude
/// Code session has had a response since, and usage elsewhere (claude.ai,
/// the apps) does not show until one does.
pub const STALE_AFTER_SECS: i64 = 30 * 60;
/// Reset times this close together belong to the same window.
const SAME_WINDOW_SECS: i64 = 15 * 60;
/// A session not heard from in this long is forgotten.
const FORGET_SESSION_SECS: i64 = 8 * 24 * 3600;
/// At most this many sessions are remembered (the oldest go first).
const MAX_SESSIONS: usize = 64;
/// How often a quiet session's entry is refreshed, so it is not forgotten
/// while it runs.
const SESSION_TOUCH_SECS: i64 = 3600;
/// Standard input beyond this is ignored (the status line JSON is a few KiB).
pub const MAX_INPUT: u64 = 1 << 20;

/// One limit: how much of it is used and when it resets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Percent used, 0–100 (a spend limit can go above 100).
    pub used_percentage: f64,
    /// When the window resets, in Unix seconds.
    pub resets_at: i64,
    /// Spend limits only: estimated spend and the limit in US dollars, and
    /// the limit's period (daily, weekly or monthly). Often absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
}

impl Window {
    pub fn new(used_percentage: f64, resets_at: i64) -> Self {
        Self {
            used_percentage,
            resets_at,
            used_usd: None,
            limit_usd: None,
            period: None,
        }
    }

    pub fn expired(&self, now: i64) -> bool {
        self.resets_at <= now
    }

    /// The share used for a bar, 0.0–1.0.
    pub fn fraction(&self) -> f32 {
        (self.used_percentage / 100.0).clamp(0.0, 1.0) as f32
    }
}

/// The windows Claude Code reports; each may be absent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RateLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_limit: Option<Window>,
}

/// Which window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    FiveHour,
    SevenDay,
    Spend,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::FiveHour, Kind::SevenDay, Kind::Spend];

    /// Short label for the menu bar and the status line.
    pub fn short(self) -> &'static str {
        match self {
            Kind::FiveHour => "5h",
            Kind::SevenDay => "7d",
            Kind::Spend => "spend",
        }
    }

    pub fn long(self) -> &'static str {
        match self {
            Kind::FiveHour => "5-hour",
            Kind::SevenDay => "Weekly",
            Kind::Spend => "Spend limit",
        }
    }
}

impl RateLimits {
    pub fn get(&self, kind: Kind) -> Option<&Window> {
        match kind {
            Kind::FiveHour => self.five_hour.as_ref(),
            Kind::SevenDay => self.seven_day.as_ref(),
            Kind::Spend => self.spend_limit.as_ref(),
        }
    }

    fn slot(&mut self, kind: Kind) -> &mut Option<Window> {
        match kind {
            Kind::FiveHour => &mut self.five_hour,
            Kind::SevenDay => &mut self.seven_day,
            Kind::Spend => &mut self.spend_limit,
        }
    }

    pub fn is_empty(&self) -> bool {
        Kind::ALL.iter().all(|&k| self.get(k).is_none())
    }
}

/// What one status line run tells: the limits, and what the printed line
/// shows besides. Only `session` and `rate_limits` are ever stored.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// A short hash of the session id ("" when there is none).
    pub session: String,
    /// The model's display name, for the printed line.
    pub model: Option<String>,
    /// Context window used, percent, for the printed line.
    pub context_percentage: Option<f64>,
    /// None when Claude Code passed no usable `rate_limits`.
    pub rate_limits: Option<RateLimits>,
}

fn number(v: &Value, key: &str) -> Option<f64> {
    v.get(key)?.as_f64().filter(|x| x.is_finite())
}

fn window(v: Option<&Value>) -> Option<Window> {
    let v = v?;
    let used = number(v, "used_percentage").filter(|p| *p >= 0.0)?;
    // Unix seconds: from 2001 to 2286. Milliseconds would be out of range.
    let resets = number(v, "resets_at").filter(|t| (1e9..1e10).contains(t))? as i64;
    let money = |key| number(v, key).filter(|x| *x >= 0.0);
    let period = v
        .get("period")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty() && p.len() <= 16 && p.chars().all(|c| c.is_ascii_alphabetic()))
        .map(str::to_string);
    Some(Window {
        used_percentage: used,
        resets_at: resets,
        used_usd: money("used_usd"),
        limit_usd: money("limit_usd"),
        period,
    })
}

/// Short, stable stand-in for a session id: the file need not hold the
/// id itself (it names the session's transcript).
pub fn session_key(id: &str) -> String {
    use sha2::Digest;
    if id.is_empty() {
        return String::new();
    }
    sha2::Sha256::digest(id.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Parse Claude Code's status line input. None when it is not a JSON
/// object; any field may be missing or malformed (it is then left out).
pub fn parse_report(input: &str) -> Option<Report> {
    let v: Value = serde_json::from_str(input).ok()?;
    v.as_object()?;
    let rate_limits = v.get("rate_limits").map(|r| RateLimits {
        five_hour: window(r.get("five_hour")),
        seven_day: window(r.get("seven_day")),
        spend_limit: window(r.get("spend_limit")),
    });
    Some(Report {
        session: session_key(v.get("session_id").and_then(Value::as_str).unwrap_or("")),
        model: v
            .pointer("/model/display_name")
            .and_then(Value::as_str)
            .map(|s| s.chars().filter(|c| !c.is_control()).take(40).collect())
            .filter(|s: &String| !s.trim().is_empty()),
        context_percentage: v
            .pointer("/context_window/used_percentage")
            .and_then(Value::as_f64)
            .filter(|p| p.is_finite() && *p >= 0.0),
        rate_limits: rate_limits.filter(|r| !r.is_empty()),
    })
}

/// "42%".
pub fn percent(p: f64) -> String {
    format!("{}%", p.round() as i64)
}

/// "$314.12".
pub fn dollars(x: f64) -> String {
    if x.fract() == 0.0 {
        format!("${x:.0}")
    } else {
        format!("${x:.2}")
    }
}

/// "45m", "2h 14m", "3d 4h": how long until something, rounded down.
pub fn duration(secs: i64) -> String {
    let s = secs.max(0);
    match s {
        0..=59 => "<1m".into(),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => match (s % 3600) / 60 {
            0 => format!("{}h", s / 3600),
            m => format!("{}h {m}m", s / 3600),
        },
        _ => match (s % 86_400) / 3600 {
            0 => format!("{}d", s / 86_400),
            h => format!("{}d {h}h", s / 86_400),
        },
    }
}

impl Report {
    /// The line Claude Code shows: "Opus · ctx 25% · 5h 42% · 7d 18%".
    pub fn status_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(m) = &self.model {
            parts.push(m.clone());
        }
        if let Some(p) = self.context_percentage {
            parts.push(format!("ctx {}", percent(p)));
        }
        if let Some(r) = &self.rate_limits {
            for kind in Kind::ALL {
                let Some(w) = r.get(kind) else { continue };
                let value = match (kind, w.used_usd, w.limit_usd) {
                    (Kind::Spend, Some(used), Some(limit)) => {
                        format!("{} / {}", dollars(used), dollars(limit))
                    }
                    _ => percent(w.used_percentage),
                };
                parts.push(format!("{} {value}", kind.short()));
            }
        }
        parts.join(" · ")
    }
}

/// What a session reported last, to tell news from repeats.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSeen {
    /// When the session was last heard from (Unix seconds; refreshed at
    /// most hourly while it only repeats itself).
    pub seen: i64,
    #[serde(flatten)]
    pub last: RateLimits,
}

/// The file: the latest limits, and the sessions they came from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default)]
    pub version: u32,
    /// When a session last reported news (Unix seconds); 0 for never.
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub rate_limits: RateLimits,
    /// By [`session_key`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sessions: BTreeMap<String, SessionSeen>,
}

/// Whether a session's first report should replace `current`.
fn better(current: Option<&Window>, new: &Window, now: i64) -> bool {
    match current {
        None => true,
        Some(c) if c.expired(now) => true,
        Some(c) if new.resets_at > c.resets_at + SAME_WINDOW_SECS => true,
        Some(c) if new.resets_at < c.resets_at - SAME_WINDOW_SECS => false,
        // The same window: usage only grows until it resets.
        Some(c) => new.used_percentage >= c.used_percentage,
    }
}

impl Limits {
    /// Take what `session` reported at `now`. Returns whether the file
    /// changed and must be written.
    pub fn apply(&mut self, session: &str, reported: &RateLimits, now: i64) -> bool {
        let previous = self.sessions.get(session);
        let known = previous.is_some();
        let news = match previous {
            None => true,
            Some(p) => Kind::ALL
                .iter()
                .any(|&k| reported.get(k).is_some_and(|w| p.last.get(k) != Some(w))),
        };
        if !news {
            // A repeat. Keep the session from being forgotten while it runs.
            return match self.sessions.get_mut(session) {
                Some(p) if now - p.seen >= SESSION_TOUCH_SECS => {
                    p.seen = now;
                    true
                }
                _ => false,
            };
        }
        let mut accepted = false;
        for kind in Kind::ALL {
            let Some(new) = reported.get(kind) else {
                continue;
            };
            if new.expired(now) {
                continue;
            }
            let slot = self.rate_limits.slot(kind);
            if known || better(slot.as_ref(), new, now) {
                *slot = Some(new.clone());
                accepted = true;
            }
        }
        if accepted {
            self.updated_at = now;
        }
        self.sessions.insert(
            session.to_string(),
            SessionSeen {
                seen: now,
                last: reported.clone(),
            },
        );
        self.forget_old_sessions(now);
        true
    }

    fn forget_old_sessions(&mut self, now: i64) {
        self.sessions
            .retain(|_, s| now - s.seen <= FORGET_SESSION_SECS);
        while self.sessions.len() > MAX_SESSIONS {
            let Some(oldest) = self
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.seen)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.sessions.remove(&oldest);
        }
    }

    /// The windows to show at `now`: those whose reset time has not passed.
    pub fn visible(&self, now: i64) -> Vec<(Kind, &Window)> {
        Kind::ALL
            .iter()
            .filter_map(|&k| self.rate_limits.get(k).map(|w| (k, w)))
            .filter(|(_, w)| !w.expired(now))
            .collect()
    }

    /// No session reported news for [`STALE_AFTER_SECS`].
    pub fn is_stale(&self, now: i64) -> bool {
        now - self.updated_at > STALE_AFTER_SECS
    }

    /// Read the file; Ok(None) when there is none.
    pub fn load(path: &Path) -> Result<Option<Limits>> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display()))
    }

    /// Write the file in one step (a temporary file, then a rename), so a
    /// reader never sees half of it.
    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("no parent directory")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!(".{FILE_NAME}.{}.{seq}.tmp", std::process::id()));
        let mut out = self.clone();
        out.version = FORMAT_VERSION;
        let written = std::fs::write(&tmp, serde_json::to_string_pretty(&out)?)
            .with_context(|| format!("writing {}", tmp.display()))
            .and_then(|()| {
                std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
            });
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }
}

/// Remove temporary files left by a run that was killed between writing
/// and renaming (Claude Code cancels a status line command when the next
/// update comes). Only called while holding the lock, when no other run
/// can be writing one.
fn remove_leftovers(dir: &Path) {
    let prefix = format!(".{FILE_NAME}.");
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Record a session's report in the file at `path`. Gives up rather than
/// wait when another run holds the lock for long (the status line must not
/// stall). Returns whether the file was written.
pub fn record(path: &Path, session: &str, reported: &RateLimits, now: i64) -> Result<bool> {
    let dir = path.parent().context("no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    crate::agent::with_lock_for(
        path,
        Duration::from_millis(300),
        Duration::from_secs(5),
        || {
            remove_leftovers(dir);
            // A damaged file is replaced rather than kept forever.
            let mut limits = Limits::load(path).ok().flatten().unwrap_or_default();
            if !limits.apply(session, reported, now) {
                return Ok(false);
            }
            limits.save(path)?;
            Ok(true)
        },
    )
}

/// Every place the file may be, the one the status line writes first:
/// `$GHVISUALIZE_CLAUDE_LIMITS_FILE` alone when set; else
/// `$XDG_RUNTIME_DIR/ghvisualize/` (in memory, private to the user) when
/// that directory exists, then ghvisualize's data directory. The app reads
/// the newest of them, so it finds the file even when Claude Code runs
/// without `XDG_RUNTIME_DIR` (or with a different one).
pub fn candidate_paths() -> Vec<PathBuf> {
    if let Some(f) = std::env::var_os(FILE_ENV).filter(|f| !f.is_empty()) {
        return vec![PathBuf::from(f)];
    }
    let mut out = Vec::new();
    if let Some(run) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
        && run.is_absolute()
        && run.is_dir()
    {
        out.push(run.join("ghvisualize").join(FILE_NAME));
    }
    if let Some(data) = crate::agent::data_dir() {
        out.push(data.join(FILE_NAME));
    }
    out
}

/// Where the status line writes.
pub fn state_path() -> Option<PathBuf> {
    candidate_paths().into_iter().next()
}

/// The time as a Unix timestamp.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// When `ts` is, in `tz`: "15:30" today, "Sat 09:00" within a week,
/// "Jan 5 09:00" beyond.
pub fn clock(ts: i64, now: i64, tz: &jiff::tz::TimeZone) -> String {
    let (Ok(at), Ok(today)) = (
        jiff::Timestamp::from_second(ts),
        jiff::Timestamp::from_second(now),
    ) else {
        return String::new();
    };
    let at = at.to_zoned_datetime(tz.clone());
    let today = today.to_zoned_datetime(tz.clone()).date();
    let format = if at.date() == today {
        "%H:%M"
    } else if (0..6 * 86_400).contains(&(ts - now)) {
        "%a %H:%M"
    } else {
        "%b %-d %H:%M"
    };
    at.strftime(format).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_766_500_000;

    fn w(p: f64, at: i64) -> Window {
        Window::new(p, at)
    }

    fn limits(five: Option<Window>, seven: Option<Window>) -> RateLimits {
        RateLimits {
            five_hour: five,
            seven_day: seven,
            spend_limit: None,
        }
    }

    #[test]
    fn parses_both_windows() {
        let r = parse_report(
            r#"{"session_id":"abc","model":{"id":"claude-opus-5-5","display_name":"Opus"},
                "context_window":{"used_percentage":25},
                "transcript_path":"/secret/t.jsonl",
                "rate_limits":{"five_hour":{"used_percentage":23.5,"resets_at":1738425600},
                               "seven_day":{"used_percentage":41.2,"resets_at":1738857600}}}"#,
        )
        .unwrap();
        let rl = r.rate_limits.as_ref().unwrap();
        assert_eq!(rl.five_hour, Some(w(23.5, 1738425600)));
        assert_eq!(rl.seven_day, Some(w(41.2, 1738857600)));
        assert_eq!(rl.spend_limit, None);
        assert_eq!(r.model.as_deref(), Some("Opus"));
        assert_eq!(r.session, session_key("abc"));
        assert_eq!(r.session.len(), 16);
        assert_eq!(r.status_line(), "Opus · ctx 25% · 5h 24% · 7d 41%");
    }

    #[test]
    fn absent_or_empty_rate_limits_are_none() {
        let r = parse_report(r#"{"model":{"display_name":"Opus"}}"#).unwrap();
        assert_eq!(r.rate_limits, None);
        assert_eq!(r.session, "");
        assert_eq!(r.status_line(), "Opus");
        let r = parse_report(r#"{"rate_limits":{}}"#).unwrap();
        assert_eq!(r.rate_limits, None);
        assert_eq!(r.status_line(), "");
        assert_eq!(parse_report("not json"), None);
        assert_eq!(parse_report("[1,2]"), None);
        assert_eq!(parse_report(""), None);
    }

    #[test]
    fn keeps_a_window_alone_and_skips_malformed_ones() {
        let r = parse_report(
            r#"{"rate_limits":{"five_hour":{"used_percentage":null,"resets_at":1738425600},
                               "seven_day":{"used_percentage":41,"resets_at":1738857600}}}"#,
        )
        .unwrap();
        let rl = r.rate_limits.unwrap();
        assert_eq!(rl.five_hour, None);
        assert_eq!(rl.seven_day, Some(w(41.0, 1738857600)));
        // Milliseconds, negative usage, strings: left out.
        for bad in [
            r#"{"used_percentage":5,"resets_at":1738425600000}"#,
            r#"{"used_percentage":-1,"resets_at":1738425600}"#,
            r#"{"used_percentage":"5","resets_at":1738425600}"#,
            r#"{"used_percentage":5}"#,
        ] {
            let r = parse_report(&format!(r#"{{"rate_limits":{{"five_hour":{bad}}}}}"#)).unwrap();
            assert_eq!(r.rate_limits, None, "{bad}");
        }
    }

    #[test]
    fn parses_spend_limit_with_and_without_dollars() {
        let r = parse_report(
            r#"{"rate_limits":{"spend_limit":{"used_percentage":62.8,"resets_at":1740787200,
                "used_usd":314.12,"limit_usd":500,"period":"monthly"}}}"#,
        )
        .unwrap();
        let s = r.rate_limits.as_ref().unwrap().spend_limit.clone().unwrap();
        assert_eq!(s.used_usd, Some(314.12));
        assert_eq!(s.limit_usd, Some(500.0));
        assert_eq!(s.period.as_deref(), Some("monthly"));
        assert_eq!(r.status_line(), "spend $314.12 / $500");
        // The dollars come later than the percentage.
        let r = parse_report(
            r#"{"rate_limits":{"spend_limit":{"used_percentage":105,"resets_at":1740787200,
                "period":"<script>"}}}"#,
        )
        .unwrap();
        let s = r.rate_limits.as_ref().unwrap().spend_limit.clone().unwrap();
        assert_eq!((s.used_usd, s.period.as_deref()), (None, None));
        assert_eq!(s.fraction(), 1.0);
        assert_eq!(r.status_line(), "spend 105%");
    }

    #[test]
    fn formats_durations() {
        assert_eq!(duration(-5), "<1m");
        assert_eq!(duration(59), "<1m");
        assert_eq!(duration(60 * 45), "45m");
        assert_eq!(duration(3600 * 2), "2h");
        assert_eq!(duration(3600 * 2 + 60 * 14 + 59), "2h 14m");
        assert_eq!(duration(86_400 * 3 + 3600 * 4), "3d 4h");
        assert_eq!(duration(86_400 * 6), "6d");
    }

    #[test]
    fn formats_clock_times() {
        let utc = jiff::tz::TimeZone::UTC;
        // 2025-12-23 14:26:40 UTC is a Tuesday.
        assert_eq!(clock(NOW + 3600, NOW, &utc), "15:26");
        assert_eq!(clock(NOW + 4 * 86_400, NOW, &utc), "Sat 14:26");
        assert_eq!(clock(NOW + 10 * 86_400, NOW, &utc), "Jan 2 14:26");
        let oslo = jiff::tz::TimeZone::fixed(jiff::tz::offset(1));
        assert_eq!(clock(NOW + 3600, NOW, &oslo), "16:26");
    }

    #[test]
    fn first_report_is_taken() {
        let mut l = Limits::default();
        let r = limits(Some(w(10.0, NOW + 3600)), Some(w(5.0, NOW + 86_400)));
        assert!(l.apply("a", &r, NOW));
        assert_eq!(l.rate_limits, r);
        assert_eq!(l.updated_at, NOW);
        // The same again is no news: nothing to write.
        assert!(!l.apply("a", &r, NOW + 30));
        assert_eq!(l.updated_at, NOW);
    }

    #[test]
    fn an_idle_session_does_not_overwrite_newer_numbers() {
        let mut l = Limits::default();
        let old = limits(Some(w(10.0, NOW + 3600)), Some(w(5.0, NOW + 86_400)));
        let fresh = limits(Some(w(40.0, NOW + 3600)), Some(w(9.0, NOW + 86_400)));
        assert!(l.apply("idle", &old, NOW));
        assert!(l.apply("busy", &fresh, NOW + 60));
        assert_eq!(l.rate_limits, fresh);
        // The idle session repeats itself (a refresh, a reset time passing):
        // ignored, however often.
        assert!(!l.apply("idle", &old, NOW + 120));
        assert_eq!(l.rate_limits, fresh);
        // A session first heard from now, with older numbers of the same
        // windows, does not win either.
        assert!(l.apply("resumed", &old, NOW + 180));
        assert_eq!(l.rate_limits, fresh);
        assert_eq!(l.updated_at, NOW + 60);
        // But news from a known session is taken, even a lower number (the
        // plan changed, say).
        let lower = limits(Some(w(12.0, NOW + 3600)), Some(w(3.0, NOW + 86_400)));
        assert!(l.apply("idle", &lower, NOW + 240));
        assert_eq!(l.rate_limits, lower);
        assert_eq!(l.updated_at, NOW + 240);
    }

    #[test]
    fn a_window_that_disappears_is_kept_and_not_news() {
        let mut l = Limits::default();
        let both = limits(Some(w(80.0, NOW + 60)), Some(w(30.0, NOW + 86_400)));
        assert!(l.apply("a", &both, NOW));
        // Claude Code drops the 5-hour window when it resets.
        let weekly_only = limits(None, Some(w(30.0, NOW + 86_400)));
        assert!(!l.apply("a", &weekly_only, NOW + 61));
        assert_eq!(l.rate_limits.five_hour, Some(w(80.0, NOW + 60)));
        // ... and the app no longer shows it.
        let shown: Vec<Kind> = l.visible(NOW + 61).iter().map(|(k, _)| *k).collect();
        assert_eq!(shown, vec![Kind::SevenDay]);
        // A new 5-hour window replaces the expired one, from any session.
        let next = limits(
            Some(w(2.0, NOW + 61 + 5 * 3600)),
            Some(w(30.0, NOW + 86_400)),
        );
        assert!(l.apply("b", &next, NOW + 120));
        assert_eq!(l.rate_limits.five_hour, Some(w(2.0, NOW + 61 + 5 * 3600)));
    }

    #[test]
    fn a_later_window_wins_and_an_earlier_one_loses() {
        let mut l = Limits::default();
        let at = NOW + 4 * 3600;
        assert!(l.apply("a", &limits(Some(w(70.0, at)), None), NOW));
        // An unknown session with an earlier window: stale, even if higher.
        assert!(l.apply("b", &limits(Some(w(90.0, NOW + 3600)), None), NOW));
        assert_eq!(l.rate_limits.five_hour, Some(w(70.0, at)));
        assert_eq!(l.updated_at, NOW);
        // A reset time a few minutes off is the same window; lower usage
        // there is old, higher usage is newer.
        assert!(l.apply("c", &limits(Some(w(65.0, at - 120)), None), NOW + 5));
        assert_eq!(l.rate_limits.five_hour, Some(w(70.0, at)));
        assert!(l.apply("d", &limits(Some(w(75.0, at + 120)), None), NOW + 6));
        assert_eq!(l.rate_limits.five_hour, Some(w(75.0, at + 120)));
        assert_eq!(l.updated_at, NOW + 6);
        // A later window.
        assert!(l.apply("e", &limits(Some(w(1.0, at + 5 * 3600)), None), NOW + 7));
        assert_eq!(l.rate_limits.five_hour, Some(w(1.0, at + 5 * 3600)));
    }

    #[test]
    fn stale_and_expired() {
        let mut l = Limits::default();
        assert!(l.is_stale(NOW));
        assert!(l.apply("a", &limits(Some(w(1.0, NOW + 100)), None), NOW));
        assert!(!l.is_stale(NOW + STALE_AFTER_SECS));
        assert!(l.is_stale(NOW + STALE_AFTER_SECS + 1));
        assert_eq!(l.visible(NOW + 99).len(), 1);
        assert!(l.visible(NOW + 100).is_empty());
        // A report of a window already past its reset is not taken.
        let mut l = Limits::default();
        assert!(l.apply("a", &limits(Some(w(1.0, NOW)), None), NOW));
        assert_eq!(l.rate_limits.five_hour, None);
        assert_eq!(l.updated_at, 0);
    }

    #[test]
    fn forgets_old_sessions_and_keeps_running_ones() {
        let mut l = Limits::default();
        let r = limits(Some(w(1.0, NOW + 3600)), None);
        for i in 0..(MAX_SESSIONS + 5) {
            l.apply(&format!("s{i}"), &r, NOW + i as i64);
        }
        assert_eq!(l.sessions.len(), MAX_SESSIONS);
        assert!(!l.sessions.contains_key("s0"));
        // A session that only repeats itself is touched hourly.
        assert!(!l.apply("s68", &r, NOW + 100));
        assert!(l.apply("s68", &r, NOW + 68 + SESSION_TOUCH_SECS));
        // Sessions quiet for over a week go.
        let later = NOW + FORGET_SESSION_SECS + 3600;
        let r2 = limits(Some(w(1.0, later + 3600)), None);
        assert!(l.apply("new", &r2, later));
        assert_eq!(l.sessions.keys().collect::<Vec<_>>(), vec!["new", "s68"]);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ghvisualize-limits-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn records_atomically_and_only_news() {
        let dir = scratch("record");
        let path = dir.join("sub").join(FILE_NAME);
        let r = limits(Some(w(42.0, NOW + 3600)), Some(w(18.0, NOW + 86_400)));
        assert_eq!(Limits::load(&path).unwrap(), None);
        assert!(record(&path, "a", &r, NOW).unwrap());
        let l = Limits::load(&path).unwrap().unwrap();
        assert_eq!(l.version, FORMAT_VERSION);
        assert_eq!(l.rate_limits, r);
        assert_eq!(l.updated_at, NOW);
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        // A repeat writes nothing.
        assert!(!record(&path, "a", &r, NOW + 1).unwrap());
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        // A temporary file left by a killed run is cleaned up; no lock or
        // temporary file stays behind.
        std::fs::write(dir.join("sub").join(format!(".{FILE_NAME}.1.0.tmp")), "{").unwrap();
        let r2 = limits(Some(w(43.0, NOW + 3600)), Some(w(18.0, NOW + 86_400)));
        assert!(record(&path, "a", &r2, NOW + 2).unwrap());
        let mut names: Vec<String> = std::fs::read_dir(dir.join("sub"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec![FILE_NAME.to_string()]);
        // The file holds the limits and a session hash, nothing else.
        let text = std::fs::read_to_string(&path).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        let mut keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["rate_limits", "sessions", "updated_at", "version"]);
        // A damaged file is replaced.
        std::fs::write(&path, "{ half").unwrap();
        assert!(record(&path, "a", &r2, NOW + 3).unwrap());
        assert_eq!(Limits::load(&path).unwrap().unwrap().rate_limits, r2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn does_not_wait_long_for_a_held_lock() {
        let dir = scratch("lock");
        let path = dir.join(FILE_NAME);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(path.with_extension("lock"), "").unwrap();
        let started = std::time::Instant::now();
        let r = limits(Some(w(1.0, NOW + 3600)), None);
        assert!(record(&path, "a", &r, NOW).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(Limits::load(&path).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
