// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! The user's drafts (`conversation.rs`) on the paired phones: the list the
//! phone sync (`phone_sync.rs`) sends, and the changes a phone asks for.
//!
//! - **The list** has every draft, but no more than [`MAX_BYTES`] of them
//!   (the oldest stay out, counted) and no more than [`MAX_TEXT`] of a text.
//!   A draft that was sent or deleted is simply not in the next list.
//! - **Versions:** each draft goes along with its version
//!   ([`Conversation::rev`]), and a change names the one it was made to. When
//!   the draft says something else by now, or was sent or deleted, nothing is
//!   done and the phone gets a note.
//! - **Requests:** each change carries an id the phone made up. The list says
//!   which ones were handled and how, so the phone knows what has not arrived
//!   yet, and the same request a second time does nothing.
//! - **Checks:** the kind, the text's size, and the repository, which the
//!   phone names as the repository status (`repo_status.rs`) does; everything
//!   else about it, the clone's path too, comes from there.
//!
//! What is said about a change ends up in the phone sync's report, which
//! `ghvisualize-agent phone-sync` prints: it never quotes a draft or names
//! its id.

use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::conversation::{self, ConvKind, ConvStatus, Conversation, DraftError};
use crate::phone_sync::{Local, Outcome, refuse, settle};
use crate::question::QuestionContext;
use crate::repo_status;

/// Bytes of a draft's text at most: a longer one goes to the phone cut (it
/// can be sent and deleted there, not changed), and none is accepted from it.
pub const MAX_TEXT: usize = 64 * 1024;
/// Bytes of all the drafts in a list at most, encoded.
pub const MAX_BYTES: usize = 512 * 1024;

/// What the phone gets about the drafts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftList {
    /// Oldest first.
    pub list: Vec<DraftSnap>,
    /// Older drafts that did not fit.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
    /// The phone's latest requests that were handled.
    #[serde(default)]
    pub done: Vec<Done>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DraftSnap {
    /// "t5"; the conversation's id once it is sent.
    pub id: String,
    /// The version, to name in a change.
    pub rev: String,
    pub kind: ConvKind,
    pub title: String,
    /// The agent it is meant for; empty for any.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<QuestionContext>,
    pub text: String,
    /// The text is longer than this.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut: bool,
    /// The files attached on the desktop, as full paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// When it was last saved.
    pub saved_at: String,
}

/// A request of the phone that was handled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Done {
    pub request: String,
    /// Why it was not carried out, when it was not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl DraftSnap {
    fn new(c: &Conversation) -> Self {
        let last = c.last();
        let mut text = last.map(|m| m.body.clone()).unwrap_or_default();
        let cut = text.len() > MAX_TEXT;
        if cut {
            let end = (0..=MAX_TEXT)
                .rev()
                .find(|i| text.is_char_boundary(*i))
                .unwrap_or(0);
            text.truncate(end);
        }
        Self {
            id: c.id.clone(),
            rev: c.rev(),
            kind: c.kind,
            title: c.title.clone(),
            to: c.to.clone(),
            context: c.context.clone(),
            text,
            cut,
            attachments: last.map(|m| m.attachments.clone()).unwrap_or_default(),
            saved_at: last.map_or(&c.created_at, |m| &m.at).clone(),
        }
    }
}

impl DraftList {
    pub fn new(drafts: &[(PathBuf, Conversation)], done: &[Done]) -> Self {
        let mut list: Vec<DraftSnap> = drafts.iter().map(|(_, c)| DraftSnap::new(c)).collect();
        let mut room = MAX_BYTES;
        let fit = list
            .iter()
            .rev()
            .take_while(|d| {
                let size = serde_json::to_vec(d).map_or(usize::MAX, |v| v.len());
                let fits = size <= room;
                room = room.saturating_sub(size);
                fits
            })
            .count();
        let more = list.len() - fit;
        list.drain(..more);
        Self {
            list,
            more,
            done: done.to_vec(),
        }
    }
}

/// The version of a draft a change was made to.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftRef {
    pub id: String,
    pub rev: String,
}

/// A repository as the phone names it.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoRef {
    /// As in the repository status: `owner/name` or `host:owner/name`.
    pub name: String,
    /// The clone's folder, telling two clones of one repository apart.
    pub clone: Option<String>,
}

/// What the user did with a draft on the phone.
#[derive(Debug, Clone, PartialEq)]
pub enum DraftAction {
    /// Wrote a new question or task: a draft, or sent at once.
    New {
        kind: ConvKind,
        text: String,
        repo: Option<RepoRef>,
        send: bool,
    },
    /// Changed a draft, and sent it if `send`.
    Edit {
        draft: DraftRef,
        kind: ConvKind,
        text: String,
        send: bool,
    },
    Send(DraftRef),
    Delete(DraftRef),
}

impl DraftAction {
    /// The start of a refusal.
    fn not_done(&self) -> &'static str {
        match self {
            DraftAction::New { send: true, .. } => "a new message was not sent",
            DraftAction::New { .. } => "a new draft was not saved",
            DraftAction::Edit { .. } => "the change to a draft was not saved",
            DraftAction::Send(_) => "a draft was not sent",
            DraftAction::Delete(_) => "a draft was not deleted",
        }
    }
}

/// Carry out what the phone asks for in `request`, unless that was done
/// before.
pub fn apply(request: &str, action: &DraftAction, local: &Local) -> Result<Outcome> {
    // Done, but the sync ended before it could note that.
    if conversation::has_request(&local.conversations, request) {
        return Ok(Outcome::Applied("a repeated request, done before".into()));
    }
    let done = carry_out(request, action, local).map_err(|e| match e.downcast_ref() {
        Some(why @ (DraftError::Changed | DraftError::Sent | DraftError::Deleted)) => {
            refuse(why.to_string())
        }
        None => e,
    });
    Ok(match settle(done)? {
        Outcome::Refused(why) => Outcome::Refused(format!("{}, because {why}", action.not_done())),
        applied => applied,
    })
}

fn carry_out(request: &str, action: &DraftAction, local: &Local) -> Result<String> {
    match action {
        DraftAction::New {
            kind,
            text,
            repo,
            send,
        } => {
            check_text(text)?;
            let context = repo.as_ref().map(|r| find_repo(r, local)).transpose()?;
            let mut c = Conversation::compose(*kind, "", "", context, text, &[])?;
            c.request = Some(request.into());
            if !send {
                c.status = ConvStatus::Draft;
            }
            let id = conversation::add_new(&local.conversations, c)?;
            Ok(if *send {
                format!("started {id}")
            } else {
                "saved a new draft".into()
            })
        }
        DraftAction::Edit {
            draft,
            kind,
            text,
            send,
        } => {
            check_text(text)?;
            conversation::update_draft(&path(draft, local)?, &draft.rev, |c| {
                if c.last().is_some_and(|m| m.body.len() > MAX_TEXT) {
                    // The phone only had the start of it.
                    return Err(refuse("its text is too long to change on a phone"));
                }
                c.edit(*kind, text);
                c.request = Some(request.into());
                if *send {
                    c.activate();
                    return Ok(format!("changed and sent {}", c.id));
                }
                Ok("changed a draft".into())
            })
        }
        DraftAction::Send(draft) => {
            conversation::update_draft(&path(draft, local)?, &draft.rev, |c| {
                c.request = Some(request.into());
                c.activate();
                Ok(format!("sent {}", c.id))
            })
        }
        DraftAction::Delete(draft) => {
            match conversation::delete_draft(&path(draft, local)?, &draft.rev) {
                // As the user wants it.
                Err(e) if e.downcast_ref() == Some(&DraftError::Deleted) => {}
                other => other?,
            }
            Ok("deleted a draft".into())
        }
    }
}

fn path(draft: &DraftRef, local: &Local) -> Result<PathBuf> {
    conversation::conversation_path_in(&local.conversations, &draft.id)
        .map_err(|_| refuse("there is no such draft"))
}

fn check_text(text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(refuse("the text is empty"));
    }
    if text.len() > MAX_TEXT {
        return Err(refuse(format!(
            "the text is longer than {} KiB",
            MAX_TEXT / 1024
        )));
    }
    Ok(())
}

/// The repository the phone names, from the status the app saved for the
/// phones: one it does not list is refused.
fn find_repo(repo: &RepoRef, local: &Local) -> Result<QuestionContext> {
    let known = repo_status::load(&repo_status::path_in(&local.state))
        .ok()
        .flatten()
        .unwrap_or_default();
    let folder = |path: &str| {
        path.trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let found = known.repos.iter().find(|r| {
        r.name == repo.name
            && repo
                .clone
                .as_ref()
                .is_none_or(|clone| *clone == folder(&r.path))
    });
    let context = found.and_then(|r| {
        let (host, name) = r.name.rsplit_once(':').unwrap_or(("github.com", &r.name));
        let (owner, name) = name.split_once('/')?;
        Some(QuestionContext {
            host: host.into(),
            owner: owner.into(),
            name: name.into(),
            path: r.path.clone(),
            ..QuestionContext::default()
        })
    });
    context.ok_or_else(|| refuse("the desktop does not know its repository"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo_status::{RepoSnap, Snapshot};

    struct World(Local, PathBuf);

    impl World {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "ghvisualize-phone-drafts-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let local = Local {
                questions: root.join("questions"),
                conversations: root.join("conversations"),
                state: root.join("instance"),
            };
            Self(local, root)
        }

        fn new_message(&self, request: &str, text: &str, repo: Option<RepoRef>) -> Outcome {
            let action = DraftAction::New {
                kind: ConvKind::Task,
                text: text.into(),
                repo,
                send: false,
            };
            apply(request, &action, &self.0).unwrap()
        }

        fn drafts(&self) -> Vec<Conversation> {
            conversation::drafts_in(&self.0.conversations)
                .into_iter()
                .map(|(_, c)| c)
                .collect()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    fn why(o: Outcome) -> String {
        match o {
            Outcome::Refused(why) => why,
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn the_repository_is_one_the_desktop_knows() {
        let w = World::new("repo");
        let repo = |name: &str, clone: Option<&str>| {
            Some(RepoRef {
                name: name.into(),
                clone: clone.map(String::from),
            })
        };
        // No status saved yet: no repository is known.
        let refused = why(w.new_message("r0", "Hi", repo("o/app", None)));
        assert_eq!(
            refused,
            "a new draft was not saved, because the desktop does not know its repository"
        );

        let snap = |name: &str, path: &str| RepoSnap {
            name: name.into(),
            path: path.into(),
            ..RepoSnap::default()
        };
        let known = Snapshot {
            at: 1,
            repos: vec![
                snap("o/app", "/home/u/src/app"),
                snap("o/app", "/home/u/src/app2/"),
                snap("ghe.example.com:o/lib", "/home/u/src/lib"),
            ],
        };
        repo_status::save(&repo_status::path_in(&w.0.state), &known).unwrap();
        for (i, (name, clone)) in [
            ("o/other", None),
            ("O/app", None),
            ("o/app", Some("elsewhere")),
            ("/home/u/src/app", None),
            ("", None),
            ("o/lib", None),
        ]
        .into_iter()
        .enumerate()
        {
            why(w.new_message(&format!("bad{i}"), "Hi", repo(name, clone)));
        }
        assert!(w.drafts().is_empty());

        w.new_message("r1", "One", repo("o/app", None));
        w.new_message("r2", "Two", repo("o/app", Some("app2")));
        w.new_message("r3", "Three", repo("ghe.example.com:o/lib", None));
        w.new_message("r4", "Four", None);
        let contexts: Vec<_> = w.drafts().into_iter().map(|c| c.context).collect();
        let context = |host: &str, name: &str, path: &str| {
            Some(QuestionContext {
                host: host.into(),
                owner: "o".into(),
                name: name.into(),
                path: path.into(),
                ..QuestionContext::default()
            })
        };
        assert_eq!(
            contexts,
            [
                context("github.com", "app", "/home/u/src/app"),
                context("github.com", "app", "/home/u/src/app2/"),
                context("ghe.example.com", "lib", "/home/u/src/lib"),
                None
            ]
        );
    }

    #[test]
    fn sizes_are_bounded() {
        let w = World::new("sizes");
        let long = "å".repeat(MAX_TEXT / 2);
        assert_eq!(
            why(w.new_message("r1", &format!("{long}x"), None)),
            "a new draft was not saved, because the text is longer than 64 KiB"
        );
        assert!(why(w.new_message("r2", " \n ", None)).ends_with("the text is empty"));
        w.new_message("r3", &long, None);
        assert_eq!(w.drafts()[0].messages[0].body, long);

        // A longer one from the desktop is cut between characters; the phone
        // can send it, but not replace what it does not have.
        let id = conversation::add_new(&w.0.conversations, {
            let text = format!("x{long}y");
            let mut c = Conversation::compose(ConvKind::Task, "", "", None, &text, &[]).unwrap();
            c.status = ConvStatus::Draft;
            c
        })
        .unwrap();
        let drafts = conversation::drafts_in(&w.0.conversations);
        let list = DraftList::new(&drafts, &[]);
        assert_eq!((list.list.len(), list.more), (2, 0));
        let cut = list.list.iter().find(|d| d.id == id).unwrap();
        assert!(cut.cut && !list.list.iter().any(|d| d.id != id && d.cut));
        assert_eq!(cut.text.len(), MAX_TEXT - 1);
        let draft = DraftRef {
            id,
            rev: cut.rev.clone(),
        };
        let edit = DraftAction::Edit {
            draft: draft.clone(),
            kind: ConvKind::Task,
            text: "short".into(),
            send: false,
        };
        let refused = why(apply("r4", &edit, &w.0).unwrap());
        assert!(refused.contains("too long to change"), "{refused}");
        let sent = apply("r5", &DraftAction::Send(draft), &w.0).unwrap();
        assert_eq!(sent, Outcome::Applied("sent t2".into()));

        // Many long ones: the newest that fit, and how many are left out.
        let many: Vec<_> = (0..20)
            .map(|i| {
                let mut c = drafts[0].1.clone();
                c.id = format!("t{i}");
                (PathBuf::new(), c)
            })
            .collect();
        let list = DraftList::new(&many, &[]);
        assert_eq!((list.list.len(), list.more), (7, 13));
        assert_eq!(list.list[0].id, "t13");
        assert_eq!(list.list[6].id, "t19");
        assert!(serde_json::to_vec(&list).unwrap().len() < MAX_BYTES + 1000);
    }
}
