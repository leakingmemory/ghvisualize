// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Questions an agent asks the user through `ghvisualize-agent ask`, for
//! decisions when no chat prompt is available (an agent running on its own).
//! Each question is a JSON file; the ghvisualize app lists open ones as
//! tasks and writes the answer into the same file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::agent::{data_dir, now_utc, write_atomic};

pub const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub version: u32,
    /// "q1", "q2", …
    pub id: String,
    /// A short headline for the task list.
    pub title: String,
    /// The question in full (Markdown).
    pub body: String,
    /// Who asks, e.g. the agent's name or task.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asked_by: String,
    /// Choices; empty for a text-only question.
    #[serde(default)]
    pub options: Vec<Choice>,
    /// More than one option may be chosen.
    #[serde(default)]
    pub multiple: bool,
    /// Whether the user may or must write a text answer.
    #[serde(default)]
    pub text: TextAnswer,
    /// What the question is about, if anything specific.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<QuestionContext>,
    /// The asking agent's note to its future self (where it was, what it
    /// will do with each answer); returned with the answer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// The conversation (a user's question or task, "t3") this question
    /// came up in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default)]
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextAnswer {
    /// No text field.
    None,
    /// A text field the user may leave empty.
    #[default]
    Optional,
    /// The user must write something.
    Required,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuestionContext {
    pub host: String,
    pub owner: String,
    pub name: String,
    /// The local clone, when known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// Files and lines the question is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<FileRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    /// Path relative to the repository's top directory.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// The line, or the last line of a range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

impl FileRef {
    /// Parse "path", "path:12" or "path:10-20".
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let (path, lines) = match s.rsplit_once(':') {
            Some((p, l)) if !l.is_empty() && l.chars().all(|c| c.is_ascii_digit() || c == '-') => {
                (p, Some(l))
            }
            _ => (s, None),
        };
        let path = path.trim_start_matches("./").to_string();
        if path.is_empty() {
            bail!("{s:?} has no file path");
        }
        let num = |n: &str| -> Result<u32> {
            n.parse::<u32>()
                .ok()
                .filter(|&n| n > 0)
                .with_context(|| format!("{n:?} in {s:?} is not a line number"))
        };
        let (start_line, line) = match lines {
            None => (None, None),
            Some(l) => match l.split_once('-') {
                Some((a, b)) => {
                    let (a, b) = (num(a)?, num(b)?);
                    if a > b {
                        bail!("the range in {s:?} runs backwards");
                    }
                    (Some(a).filter(|&a| a != b), Some(b))
                }
                None => (None, Some(num(l)?)),
            },
        };
        Ok(FileRef {
            path,
            start_line,
            line,
        })
    }

    pub fn display(&self) -> String {
        match (self.start_line, self.line) {
            (Some(s), Some(l)) => format!("{}:{s}-{l}", self.path),
            (_, Some(l)) => format!("{}:{l}", self.path),
            _ => self.path.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Waiting for the user.
    #[default]
    Pending,
    Answered,
    /// The user chose not to answer (the agent should decide itself).
    Declined,
    /// The agent took the question back.
    Withdrawn,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Answered => "answered",
            Status::Declined => "declined",
            Status::Withdrawn => "withdrawn",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// Labels of the chosen options.
    #[serde(default)]
    pub choices: Vec<String>,
    /// The user's text (also the reason when declining).
    #[serde(default)]
    pub text: String,
    pub at: String,
}

impl Question {
    /// Check that an answer fits the question.
    pub fn check_answer(&self, choices: &[String], text: &str) -> Result<(), String> {
        if !self.options.is_empty() {
            if choices.is_empty() {
                return Err("Choose an option.".into());
            }
            if !self.multiple && choices.len() > 1 {
                return Err("Choose only one option.".into());
            }
            if let Some(c) = choices
                .iter()
                .find(|c| !self.options.iter().any(|o| o.label == **c))
            {
                return Err(format!("{c:?} is not one of the options."));
            }
        }
        if self.text == TextAnswer::Required && text.trim().is_empty() {
            return Err("This question needs a written answer.".into());
        }
        Ok(())
    }

    pub fn set_answer(&mut self, status: Status, choices: Vec<String>, text: &str) {
        self.status = status;
        self.answer = Some(Answer {
            choices,
            text: text.trim().to_string(),
            at: now_utc(),
        });
    }
}

/// Where questions are kept. `GHVISUALIZE_QUESTIONS_DIR` overrides it.
pub fn questions_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("GHVISUALIZE_QUESTIONS_DIR") {
        return Some(PathBuf::from(d));
    }
    data_dir().map(|d| d.join("questions"))
}

pub fn question_path(id: &str) -> Result<PathBuf> {
    question_path_in(
        &questions_dir().context("no data directory for questions")?,
        id,
    )
}

/// The file of question `id` in `dir`; fails unless `id` is a question id.
pub fn question_path_in(dir: &Path, id: &str) -> Result<PathBuf> {
    if !id.starts_with('q') || id.len() < 2 || !id[1..].chars().all(|c| c.is_ascii_digit()) {
        bail!("{id:?} is not a question id (q1, q2, …)");
    }
    Ok(dir.join(format!("{id}.json")))
}

pub fn load(path: &Path) -> Result<Option<Question>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let q: Question =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(q))
}

pub fn save(path: &Path, q: &mut Question) -> Result<()> {
    q.version = FORMAT_VERSION;
    write_atomic(path, serde_json::to_string_pretty(q)?.as_bytes())
}

/// Load, change and save a question under its lock, so the app answering
/// and an agent withdrawing at the same time cannot overwrite each other.
pub fn update<T>(path: &Path, f: impl FnOnce(&mut Question) -> Result<T>) -> Result<T> {
    crate::agent::with_lock(path, || {
        let mut q = load(path)?.with_context(|| format!("{} does not exist", path.display()))?;
        let out = f(&mut q)?;
        save(path, &mut q)?;
        Ok(out)
    })
}

/// Store a new question under the next free id and return the id.
pub fn create(mut q: Question) -> Result<String> {
    let dir = questions_dir().context("no data directory for questions")?;
    let last = list_in(&dir)
        .iter()
        .filter_map(|(_, q)| q.id[1..].parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    let (id, path) = crate::agent::claim_numbered_file(&dir, "q", last)?;
    q.id = id.clone();
    q.created_at = now_utc();
    save(&path, &mut q)?;
    Ok(id)
}

/// Every question, oldest first.
pub fn list() -> Vec<(PathBuf, Question)> {
    questions_dir().map(|d| list_in(&d)).unwrap_or_default()
}

/// Every question in `dir`, oldest first.
pub fn list_in(dir: &Path) -> Vec<(PathBuf, Question)> {
    let mut out: Vec<(PathBuf, Question)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "json")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| question_path(s).is_ok())
        })
        // A file that is still being created is empty; skip it.
        .filter_map(|p| load(&p).ok().flatten().map(|q| (p, q)))
        .collect();
    out.sort_by_key(|(_, q)| q.id[1..].parse::<u64>().unwrap_or(0));
    out
}

/// Lines `start..=end` of a file in a clone, for showing a reference; at most
/// `max` lines.
pub fn read_lines(clone: &str, r: &FileRef, max: usize) -> Result<Vec<(u32, String)>> {
    if r.path.split('/').any(|c| c == "..") || r.path.starts_with('/') {
        bail!("{} is outside the repository", r.path);
    }
    let file = Path::new(clone).join(&r.path);
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let Some(last) = r.line else {
        return Ok(Vec::new());
    };
    let first = r.start_line.unwrap_or(last);
    Ok(text
        .lines()
        .enumerate()
        .map(|(i, l)| (i as u32 + 1, l.to_string()))
        .filter(|(n, _)| *n >= first && *n <= last)
        .take(max)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_refs() {
        let r = FileRef::parse("src/a.rs:10-20").unwrap();
        assert_eq!(
            (r.path.as_str(), r.start_line, r.line),
            ("src/a.rs", Some(10), Some(20))
        );
        let r = FileRef::parse("./src/a.rs:7").unwrap();
        assert_eq!(
            (r.path.as_str(), r.start_line, r.line),
            ("src/a.rs", None, Some(7))
        );
        let r = FileRef::parse("README.md").unwrap();
        assert_eq!((r.start_line, r.line), (None, None));
        // A one-line range is just the line.
        assert_eq!(FileRef::parse("a:5-5").unwrap().start_line, None);
        assert!(FileRef::parse("a:9-3").is_err());
        assert!(FileRef::parse("a:0").is_err());
        assert!(FileRef::parse(":3").is_err());
        assert_eq!(FileRef::parse("a:3-9").unwrap().display(), "a:3-9");
    }

    #[test]
    fn checks_answers() {
        let mut q = Question {
            options: vec![
                Choice {
                    label: "A".into(),
                    ..Choice::default()
                },
                Choice {
                    label: "B".into(),
                    ..Choice::default()
                },
            ],
            ..Question::default()
        };
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(q.check_answer(&s(&[]), "").is_err());
        assert!(q.check_answer(&s(&["A"]), "").is_ok());
        assert!(q.check_answer(&s(&["A", "B"]), "").is_err());
        assert!(q.check_answer(&s(&["C"]), "").is_err());
        q.multiple = true;
        assert!(q.check_answer(&s(&["A", "B"]), "").is_ok());
        q.text = TextAnswer::Required;
        assert!(q.check_answer(&s(&["A"]), "  ").is_err());
        q.options.clear();
        assert!(q.check_answer(&s(&[]), "free text").is_ok());
    }

    #[test]
    fn records_answers() {
        let mut q = Question::default();
        q.set_answer(Status::Declined, Vec::new(), "  you decide \n");
        assert_eq!(q.status, Status::Declined);
        let a = q.answer.as_ref().unwrap();
        assert_eq!(a.text, "you decide");
        assert!(crate::model::parse_utc_timestamp(&a.at).is_some());
        let json = serde_json::to_string(&q).unwrap();
        assert!(json.contains("\"declined\""));
        assert_eq!(serde_json::from_str::<Question>(&json).unwrap(), q);
    }

    #[test]
    fn creates_numbered_questions() {
        let dir = std::env::temp_dir().join(format!("ghvisualize-q-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, id) in ["q1", "q2", "q10"].iter().enumerate() {
            let mut q = Question {
                id: id.to_string(),
                title: format!("t{i}"),
                ..Question::default()
            };
            save(&dir.join(format!("{id}.json")), &mut q).unwrap();
        }
        std::fs::write(dir.join("notes.json"), "{}").unwrap();
        let ids: Vec<String> = list_in(&dir).into_iter().map(|(_, q)| q.id).collect();
        assert_eq!(ids, vec!["q1", "q2", "q10"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
