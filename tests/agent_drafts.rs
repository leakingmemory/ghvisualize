// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! `ghvisualize-agent` never shows a draft the user has not sent, and picks
//! it up once they do. Runs the tool itself, on data in a temporary
//! directory.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use ghvisualize::conversation::{self, ConvKind, ConvStatus, Conversation};

/// The draft's text; no command may print it.
const SECRET: &str = "Rewrite the parser";

struct World(PathBuf);

impl World {
    /// `t1`, a draft from long ago, and `t2`, sent after it was written.
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("ghvisualize-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let w = Self(dir);
        w.add(SECRET, ConvStatus::Draft, "2026-01-01T00:00:00Z");
        w
    }

    fn add(&self, text: &str, status: ConvStatus, at: &str) -> String {
        let mut c = Conversation::compose(ConvKind::Task, "", "", None, text, &[]).unwrap();
        c.status = status;
        c.created_at = at.into();
        c.messages[0].at = at.into();
        conversation::add_new(&self.0.join("conversations"), c).unwrap()
    }

    fn draft(&self) -> PathBuf {
        self.0.join("conversations/t1.json")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ghvisualize-agent"));
        c.args(args)
            .stdin(Stdio::null())
            .env(
                "GHVISUALIZE_CONVERSATIONS_DIR",
                self.0.join("conversations"),
            )
            .env("GHVISUALIZE_QUESTIONS_DIR", self.0.join("questions"))
            .env("GHVISUALIZE_AGENTS_DIR", self.0.join("agents"))
            .env("GHVISUALIZE_REVIEWS_DIR", self.0.join("reviews"))
            .env("GHVISUALIZE_INSTANCE_DIR", self.0.join("instance"));
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The ids in the output of `inbox --json`.
fn ids(out: &Output) -> Vec<String> {
    let list: Vec<Conversation> = serde_json::from_slice(&out.stdout).expect("a JSON list");
    list.into_iter().map(|c| c.id).collect()
}

#[test]
fn inbox_leaves_drafts_out() {
    let w = World::new("inbox");
    for args in [
        &["inbox"][..],
        &["inbox", "--from", "bot"],
        &["inbox", "--json"],
        &["inbox", "--all"],
        &["inbox", "--all", "--json"],
        &["inbox", "--from", "bot", "--wait", "--timeout", "1"],
    ] {
        let out = w.run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
        assert!(!text(&out).contains(SECRET), "{args:?}");
    }
    w.add("Fix the build", ConvStatus::Open, "2026-02-01T00:00:00Z");
    for args in [&["inbox", "--json"][..], &["inbox", "--all", "--json"]] {
        assert_eq!(ids(&w.run(args)), ["t2"], "{args:?}");
    }
}

#[test]
fn every_command_refuses_a_drafts_id() {
    let w = World::new("refuse");
    let before = std::fs::read(w.draft()).unwrap();
    for args in [
        &["read", "t1"][..],
        &["read", "t1", "--json"],
        &["take", "t1", "--from", "bot"],
        &["release", "t1", "--from", "bot"],
        &["reply", "t1", "--from", "bot", "--body", "Hi"],
        &["reply", "t1", "--body", "Hi"],
        &["done", "t1", "--from", "bot", "--body", "Done"],
        &["done", "t1", "--from", "bot", "--failed"],
        &["ask", "--task", "t1", "--title", "Q?", "--body", "Q?"],
    ] {
        let out = w.run(args);
        let said = text(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {said}");
        assert!(
            said.contains("t1: it is a draft the user has not sent yet"),
            "{args:?}: {said}"
        );
        assert!(!said.contains(SECRET), "{args:?}: {said}");
    }
    assert_eq!(std::fs::read(w.draft()).unwrap(), before);
    assert!(!w.0.join("questions/q1.json").exists());
}

#[test]
fn a_waiting_inbox_gets_a_draft_once_it_is_sent() {
    let w = World::new("wait");
    let mut waiting = w
        .command(&[
            "inbox",
            "--from",
            "bot",
            "--wait",
            "--timeout",
            "60",
            "--json",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert!(waiting.try_wait().unwrap().is_none(), "it saw the draft");
    let draft = conversation::load(&w.draft()).unwrap().unwrap();
    conversation::activate(&w.draft(), &draft.rev()).unwrap();
    let out = waiting.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(ids(&out), ["t1"]);

    // It counts from now: after what was sent meanwhile, and "just started".
    w.add("Fix the build", ConvStatus::Open, "2026-02-01T00:00:00Z");
    assert_eq!(ids(&w.run(&["inbox", "--json"])), ["t2", "t1"]);
    let said = text(&w.run(&["read", "t1"]));
    assert!(said.contains(SECRET), "{said}");
    assert!(said.contains("started just now"), "{said}");
    let out = w.run(&["take", "t1", "--from", "bot"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = w.run(&["done", "t1", "--from", "bot", "--body", "Done"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

/// A draft written on a paired phone is as private as one written here, and
/// so is what the phone sync says about it.
#[test]
fn a_draft_from_a_phone_is_private_until_it_is_sent() {
    use ghvisualize::phone_drafts::{self, DraftAction, DraftRef};
    use ghvisualize::phone_sync::{Local, Outcome};
    let w = World::new("phone");
    std::fs::remove_file(w.draft()).unwrap();
    let local = Local {
        questions: w.0.join("questions"),
        conversations: w.0.join("conversations"),
        state: w.0.join("instance"),
    };
    let phone = |request: &str, action: DraftAction| {
        let outcome = phone_drafts::apply(request, &action, &local).unwrap();
        assert!(!format!("{outcome:?}").contains(SECRET), "{outcome:?}");
        outcome
    };
    let new = DraftAction::New {
        kind: ConvKind::Task,
        text: SECRET.into(),
        repo: None,
        send: false,
    };
    assert_eq!(
        phone("aaaa0001", new),
        Outcome::Applied("saved a new draft".into())
    );
    for args in [
        &["inbox"][..],
        &["inbox", "--all"],
        &["inbox", "--all", "--json"],
        &["read", "t1"],
        &["take", "t1", "--from", "bot"],
    ] {
        let out = w.run(args);
        assert!(!out.status.success(), "{args:?}: {}", text(&out));
        assert!(!text(&out).contains(SECRET), "{args:?}");
    }
    let draft = DraftRef {
        id: "t1".into(),
        rev: conversation::load(&w.draft()).unwrap().unwrap().rev(),
    };
    let stale = DraftRef {
        rev: "0".repeat(32),
        ..draft.clone()
    };
    assert!(matches!(
        phone("aaaa0002", DraftAction::Send(stale)),
        Outcome::Refused(_)
    ));
    assert_eq!(w.run(&["inbox"]).status.code(), Some(2));
    phone("aaaa0003", DraftAction::Send(draft));
    assert_eq!(ids(&w.run(&["inbox", "--json"])), ["t1"]);
}
