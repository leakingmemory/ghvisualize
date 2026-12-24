// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Keeping paired phones up to date through the drop-box (`dropbox.rs`),
//! and applying what the user does on them.
//!
//! One pass ([`sync_all`]; the app runs one every [`SYNC_EVERY`], and
//! `ghvisualize-agent phone-sync` runs one on demand) does this for each
//! phone in `peers.json`:
//!
//! 1. It publishes this desktop's receiving-key certificate when the key
//!    has rotated, and once a day anyway, so the phone always has a current
//!    key to seal to (a certificate is valid for 14 days, keys rotate
//!    weekly).
//! 2. It takes the phone's messages from the inbox and applies them to the
//!    questions and conversations the app and `ghvisualize-agent` use: an
//!    answer to a question, a reply in a conversation, dismissing one, a
//!    note, which starts a new conversation for the agents, or writing,
//!    changing, sending or deleting a draft (`phone_drafts.rs`). An action
//!    that cannot be applied (the question was answered meanwhile, say) is
//!    sent back to the phone as a note saying why.
//! 3. It sends every open question and conversation whose content changed
//!    since it was last sent. Once an item is no longer open (answered,
//!    declined, withdrawn, dismissed), its final state is sent once, if the
//!    phone had it.
//! 4. It sends the repository status the app last saved
//!    (`repo_status.rs`) when its content changed, and at most every
//!    [`REPOS_HEARTBEAT`] when only its time did, so the phone can tell how
//!    current it is. It is read-only: the phone sends nothing about it.
//! 5. It sends the list of the user's drafts when it changed, to a phone
//!    that asked for them. (Agents never see a draft; this is the only way
//!    one leaves the desktop.)
//!
//! The plaintext of each sealed message is UTF-8 JSON with a `type`, as the
//! phone app defines it (`protocol/Envelope.kt`). Desktop to phone:
//! ```text
//! {"v":1,"type":"question","question":{…the question's JSON…}}
//! {"v":1,"type":"conversation","conversation":{…the conversation's JSON…}}
//! {"v":1,"type":"repos","repos":{"at":…,"repos":[…]},"drafts_on":false}   (repo_status::Snapshot)
//! {"v":1,"type":"drafts","drafts":{"list":[…],"done":[…]}}   (phone_drafts::DraftList)
//! {"v":1,"type":"text","body":"…"}
//! ```
//! Phone to desktop:
//! ```text
//! {"v":1,"type":"answer","question_id":"q3","status":"answered","choices":["…"],"text":"…"}
//! {"v":1,"type":"reply","body":"…","conversation_id":"t3"}
//! {"v":1,"type":"dismiss","conversation_id":"t3"}
//! {"v":1,"type":"text","body":"…"}
//! {"v":1,"type":"drafts-on"}
//! {"v":1,"type":"draft-save","body":"…","request":"…","kind":"task","repo":"o/app","clone":"app","send":false}
//! {"v":1,"type":"draft-save","body":"…","conversation_id":"t5","request":"…","rev":"…","kind":"task","send":false}
//! {"v":1,"type":"draft-send","conversation_id":"t5","request":"…","rev":"…"}
//! {"v":1,"type":"draft-delete","conversation_id":"t5","request":"…","rev":"…"}
//! ```
//! (`status` is `answered` or `declined`; `kind` is `question` or `task`.)
//! Like the phone, a plaintext that is not a JSON object with a `type`
//! counts as a text.
//!
//! **Drafts and older versions.** A phone app from before drafts would show
//! a list of them as a note in raw JSON, and as a conversation a draft would
//! look like open work; so a phone only gets drafts after it asked with
//! `drafts-on`. It asks when a repository status says `"drafts_on":false`:
//! this desktop has drafts for phones, but does not send them to this one.
//! Older phones ignore the field; to a desktop without it, a newer phone
//! sends nothing about drafts.
//!
//! The phone keeps one copy of each question and conversation: the one sent
//! last (by `sent_at`, in seconds). So a new version of an item goes out
//! no earlier than the second after the previous one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::conversation::{self, Author, ConvKind, ConvStatus, Conversation};
use crate::dropbox::{BlobStore, Mailbox, S3Config, S3Store, short_id};
use crate::instance_key::InstanceKey;
use crate::pairing::{self, Peer};
use crate::phone_drafts::{self, Done, DraftAction, DraftList, DraftRef, RepoRef};
use crate::question::{self, Question, Status};
use crate::repo_status::{self, Snapshot};
use crate::sealed::{self, ReceivingKeys};

/// How often the app syncs while it runs (the phone app polls about as
/// often while it is open).
pub const SYNC_EVERY: Duration = Duration::from_secs(20);
/// The receiving-key certificate is published again after this long even
/// when the key has not rotated, in case the object was lost.
const REPUBLISH_AFTER: u64 = 24 * 3600;
/// A sync lock older than this was left by a process that died.
const STALE_LOCK: Duration = Duration::from_secs(600);
/// The repository status goes out again after this long (seconds) when only
/// its time changed, so the phone can tell the desktop still watches.
pub const REPOS_HEARTBEAT: u64 = 3600;
/// The key of the repository status in `sync-<id>.json` and reports.
const REPOS: &str = "repos";
/// The same for the list of drafts.
const DRAFTS: &str = "drafts";
/// How many of a phone's handled requests are remembered.
const MAX_DONE: usize = 200;

/// A message for the phone.
#[derive(Serialize)]
struct Outgoing<'a> {
    v: u32,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<&'a Question>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conversation: Option<&'a Conversation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repos: Option<&'a Snapshot>,
    /// With `repos`: whether this phone gets the drafts.
    #[serde(skip_serializing_if = "Option::is_none")]
    drafts_on: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    drafts: Option<&'a DraftList>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
}

impl<'a> Outgoing<'a> {
    fn new(kind: &'a str) -> Self {
        Self {
            v: 1,
            kind,
            question: None,
            conversation: None,
            repos: None,
            drafts_on: None,
            drafts: None,
            body: None,
        }
    }

    fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("plain data serializes")
    }
}

/// The plaintext of a question for the phone.
pub fn question_message(q: &Question) -> Vec<u8> {
    Outgoing {
        question: Some(q),
        ..Outgoing::new("question")
    }
    .encode()
}

/// The plaintext of a conversation for the phone.
pub fn conversation_message(c: &Conversation) -> Vec<u8> {
    Outgoing {
        conversation: Some(c),
        ..Outgoing::new("conversation")
    }
    .encode()
}

/// The plaintext of the repository status alone, as versions from before
/// drafts on phones send it.
pub fn repos_message(snapshot: &Snapshot) -> Vec<u8> {
    Outgoing {
        repos: Some(snapshot),
        ..Outgoing::new(REPOS)
    }
    .encode()
}

/// The plaintext of the repository status for the phone, saying whether it
/// gets the drafts.
pub fn repos_and_drafts_message(snapshot: &Snapshot, drafts_on: bool) -> Vec<u8> {
    Outgoing {
        repos: Some(snapshot),
        drafts_on: Some(drafts_on),
        ..Outgoing::new(REPOS)
    }
    .encode()
}

/// The plaintext of the list of drafts for the phone.
pub fn drafts_message(drafts: &DraftList) -> Vec<u8> {
    Outgoing {
        drafts: Some(drafts),
        ..Outgoing::new(DRAFTS)
    }
    .encode()
}

/// The plaintext of a note for the phone.
pub fn text_message(body: &str) -> Vec<u8> {
    Outgoing {
        body: Some(body),
        ..Outgoing::new("text")
    }
    .encode()
}

/// A message from the phone, as JSON; unknown fields are ignored.
#[derive(Deserialize)]
struct Incoming {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    question_id: Option<String>,
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    choices: Option<Vec<String>>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    rev: Option<String>,
    #[serde(default, rename = "kind")]
    conversation_kind: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    clone: Option<String>,
    #[serde(default)]
    send: Option<bool>,
}

/// The id of the phone's request in a message, whatever else it says.
fn request_id(plaintext: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(plaintext).ok()?;
    let id = v.get("request")?.as_str()?;
    let ok = (8..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric());
    ok.then(|| id.to_string())
}

/// What the user did on the phone.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Answered (or declined) a question.
    Answer {
        question: String,
        status: Status,
        choices: Vec<String>,
        text: String,
    },
    /// Asked further in a conversation.
    Reply { conversation: String, body: String },
    /// Closed a conversation.
    Dismiss { conversation: String },
    /// Sent a note to the desktop.
    Note { body: String },
    /// Nothing yet: the phone can show drafts and asks for them.
    WantDrafts,
    /// Wrote, changed, sent or deleted a draft.
    Draft {
        request: String,
        action: DraftAction,
    },
}

impl Action {
    /// The action in a message from the phone, or why it is not one.
    pub fn parse(plaintext: &[u8]) -> Result<Self, String> {
        let text = String::from_utf8_lossy(plaintext);
        let e = match serde_json::from_str::<Incoming>(&text) {
            Ok(e) => e,
            Err(_) => {
                // A malformed envelope is no note: a note goes to the agents,
                // and this could be a draft.
                let v = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
                if let Some(kind) = v.get("type").and_then(|t| t.as_str()) {
                    return Err(format!("a {kind:?} message that is not well-formed"));
                }
                // Like the phone: anything that is not an envelope is a text.
                return Ok(Action::Note {
                    body: text.trim().to_string(),
                });
            }
        };
        let kind = e.kind.as_str();
        let need = |v: Option<String>, field: &str| {
            v.map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("a {kind:?} message without {field}"))
        };
        match kind {
            "answer" => {
                let status = match e.status.as_deref() {
                    Some("answered") => Status::Answered,
                    Some("declined") => Status::Declined,
                    other => return Err(format!("an answer with the status {other:?}")),
                };
                Ok(Action::Answer {
                    question: need(e.question_id, "question_id")?,
                    status,
                    choices: e.choices.unwrap_or_default(),
                    text: e.text.unwrap_or_default(),
                })
            }
            "reply" => Ok(Action::Reply {
                conversation: need(e.conversation_id, "conversation_id")?,
                body: need(e.body, "a body")?,
            }),
            "dismiss" => Ok(Action::Dismiss {
                conversation: need(e.conversation_id, "conversation_id")?,
            }),
            "text" => Ok(Action::Note {
                body: need(e.body, "a body")?,
            }),
            "drafts-on" => Ok(Action::WantDrafts),
            "draft-save" | "draft-send" | "draft-delete" => {
                let request = request_id(plaintext)
                    .ok_or_else(|| format!("a {kind:?} message without a request id"))?;
                let draft = |id| -> Result<DraftRef, String> {
                    Ok(DraftRef {
                        id: need(Some(id), "conversation_id")?,
                        rev: need(e.rev, "rev")?,
                    })
                };
                let action = match (kind, e.conversation_id) {
                    ("draft-save", id) => {
                        let text = e.body.unwrap_or_default();
                        let send = e.send.unwrap_or(false);
                        let kind = match e.conversation_kind.as_deref() {
                            Some("question") => ConvKind::Question,
                            Some("task") => ConvKind::Task,
                            other => {
                                let other = other.unwrap_or_default();
                                return Err(format!("a draft of the unknown kind {other:?}"));
                            }
                        };
                        match id {
                            Some(id) => DraftAction::Edit {
                                draft: draft(id)?,
                                kind,
                                text,
                                send,
                            },
                            None => DraftAction::New {
                                kind,
                                text,
                                repo: e.repo.map(|name| RepoRef {
                                    name,
                                    clone: e.clone,
                                }),
                                send,
                            },
                        }
                    }
                    ("draft-send", Some(id)) => DraftAction::Send(draft(id)?),
                    (_, Some(id)) => DraftAction::Delete(draft(id)?),
                    (_, None) => {
                        return Err(format!("a {kind:?} message without conversation_id"));
                    }
                };
                Ok(Action::Draft { request, action })
            }
            other => Err(format!("a message of the unknown type {other:?}")),
        }
    }
}

/// Where the questions and conversations are, and the per-phone files.
#[derive(Clone, Debug)]
pub struct Local {
    pub questions: PathBuf,
    pub conversations: PathBuf,
    /// The instance directory: what was sent to each phone
    /// (`sync-<id>.json`) and the ids of the messages taken from it
    /// (`seen-<id>.json`).
    pub state: PathBuf,
}

impl Local {
    /// The directories the app and `ghvisualize-agent` use.
    pub fn default_dirs() -> Result<Self> {
        Ok(Self {
            questions: question::questions_dir().context("no data directory for questions")?,
            conversations: conversation::conversations_dir()
                .context("no data directory for conversations")?,
            state: crate::instance_key::key_dir().context("no data directory")?,
        })
    }

    fn file(&self, kind: &str, peer: &str, ext: &str) -> PathBuf {
        self.state.join(format!("{kind}-{peer}.{ext}"))
    }
}

/// What applying an action came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Done; says what was done.
    Applied(String),
    /// Not applied; says why.
    Refused(String),
}

/// A reason not to apply an action, raised inside an update.
#[derive(Debug)]
struct Refusal(String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

pub(crate) fn refuse(why: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Refusal(why.into()))
}

/// A refusal raised inside an update becomes an outcome; other errors
/// (I/O, locks) stay errors, so the message is kept and tried again.
pub(crate) fn settle(result: Result<String>) -> Result<Outcome> {
    match result {
        Ok(done) => Ok(Outcome::Applied(done)),
        Err(e) => match e.downcast_ref::<Refusal>() {
            Some(r) => Ok(Outcome::Refused(r.0.clone())),
            None => Err(e),
        },
    }
}

/// [`conversation::update`] refuses a draft; make that an outcome with
/// `why`. A phone gets drafts as such, not as conversations, so this only
/// meets an id it got wrong.
fn refuse_draft(e: anyhow::Error, why: String) -> anyhow::Error {
    match e.downcast_ref::<conversation::Refusal>() {
        Some(conversation::Refusal::Draft) => refuse(why),
        _ => e,
    }
}

/// Apply an action to the questions and conversations in `local`, as the
/// app's own dialogs would.
pub fn apply(action: &Action, local: &Local) -> Result<Outcome> {
    match action {
        Action::Answer {
            question: id,
            status,
            choices,
            text,
        } => {
            let Ok(path) = question::question_path_in(&local.questions, id) else {
                return Ok(Outcome::Refused(format!("{id:?} is not a question id")));
            };
            if question::load(&path)?.is_none() {
                return Ok(Outcome::Refused(format!(
                    "there is no question {id} on the desktop"
                )));
            }
            settle(question::update(&path, |q| {
                if q.status != Status::Pending {
                    return Err(refuse(format!("{id} is already {}", q.status.name())));
                }
                let choices = match status {
                    Status::Answered => {
                        q.check_answer(choices, text)
                            .map_err(|e| refuse(format!("the answer to {id} does not fit: {e}")))?;
                        choices.clone()
                    }
                    _ => Vec::new(),
                };
                let what = match (*status, choices.is_empty()) {
                    (Status::Declined, _) => format!("{id} declined"),
                    (_, true) => format!("{id} answered"),
                    (_, false) => format!("{id} answered: {}", choices.join(", ")),
                };
                q.set_answer(*status, choices, text);
                Ok(what)
            }))
        }
        Action::Reply {
            conversation: id,
            body,
        } => {
            let Some(path) = conversation_file(local, id)? else {
                return Ok(Outcome::Refused(format!(
                    "there is no conversation {id} on the desktop"
                )));
            };
            settle(
                conversation::update(&path, |c| {
                    if c.status == ConvStatus::Dismissed {
                        return Err(refuse(format!(
                            "{id} was dismissed, so this was not added: {body}"
                        )));
                    }
                    c.add(Author::User, "", body);
                    Ok(format!("replied in {id}"))
                })
                .map_err(|e| {
                    refuse_draft(
                        e,
                        format!(
                            "{id} is a draft that was not sent yet, so this was not added: {body}"
                        ),
                    )
                }),
            )
        }
        Action::Dismiss { conversation: id } => {
            let Some(path) = conversation_file(local, id)? else {
                return Ok(Outcome::Refused(format!(
                    "there is no conversation {id} on the desktop"
                )));
            };
            settle(
                conversation::update(&path, |c| {
                    c.status = ConvStatus::Dismissed;
                    Ok(format!("dismissed {id}"))
                })
                .map_err(|e| {
                    refuse_draft(
                        e,
                        format!("{id} is a draft that was not sent yet; it was not dismissed"),
                    )
                }),
            )
        }
        Action::Note { body } => {
            if body.trim().is_empty() {
                return Ok(Outcome::Refused("an empty note".into()));
            }
            let id = conversation::create_in(
                &local.conversations,
                ConvKind::Question,
                "",
                "",
                None,
                body,
                &[],
            )?;
            Ok(Outcome::Applied(format!("note: started {id}")))
        }
        Action::WantDrafts => Ok(Outcome::Applied("the phone gets the drafts".into())),
        Action::Draft { request, action } => phone_drafts::apply(request, action, local),
    }
}

/// The file of an existing conversation; None when there is none.
fn conversation_file(local: &Local, id: &str) -> Result<Option<PathBuf>> {
    let Ok(path) = conversation::conversation_path_in(&local.conversations, id) else {
        return Ok(None);
    };
    Ok(conversation::load(&path)?.map(|_| path))
}

/// What was last sent to a phone, kept in `sync-<id>.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SyncState {
    /// The receiving key (its key id, hex) last published for the phone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    /// When it was published (Unix seconds).
    #[serde(default)]
    key_at: u64,
    /// The version of each item last sent ("question:q3",
    /// "conversation:t2"): a digest of the message and when it was sent.
    #[serde(default)]
    sent: BTreeMap<String, Sent>,
    /// The phone asked for the user's drafts.
    #[serde(default)]
    drafts: bool,
    /// Its latest requests that were handled, oldest first.
    #[serde(default)]
    done: Vec<Done>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Sent {
    digest: String,
    at: u64,
}

impl SyncState {
    fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(t) => {
                serde_json::from_str(&t).with_context(|| format!("parsing {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        crate::agent::write_atomic(path, serde_json::to_string_pretty(self)?.as_bytes())
    }

    /// Have the list of drafts go out again, changed or not.
    fn resend_drafts(&mut self) {
        self.drafts = true;
        if let Some(sent) = self.sent.get_mut(DRAFTS) {
            sent.digest.clear();
        }
    }

    fn is_done(&self, request: &str) -> bool {
        self.done.iter().any(|d| d.request == request)
    }

    /// Note how a request ended; the next list of drafts tells the phone.
    fn note_done(&mut self, request: String, refused: Option<String>) {
        self.drafts = true;
        self.done.push(Done { request, refused });
        let excess = self.done.len().saturating_sub(MAX_DONE);
        self.done.drain(..excess);
    }
}

/// A question, a conversation, the repository status or the list of drafts
/// as the phone gets it.
struct Item {
    key: String,
    message: Vec<u8>,
    digest: String,
    /// Waiting for the user or an agent: always sent; closed ones only to
    /// update a phone that has them.
    open: bool,
    /// For the repository status: when it was made. The digest leaves the
    /// time out; a newer one goes out again after [`REPOS_HEARTBEAT`].
    made_at: Option<u64>,
}

impl Item {
    /// Whether the phone should get this item, given what it got last.
    fn due(&self, last: Option<&Sent>, now: u64) -> bool {
        match last {
            None => self.open,
            Some(s) if s.digest != self.digest => true,
            Some(s) => self
                .made_at
                .is_some_and(|made| made > s.at && now.saturating_sub(s.at) >= REPOS_HEARTBEAT),
        }
    }
}

fn items(local: &Local, state: &SyncState) -> Vec<Item> {
    let questions = question::list_in(&local.questions)
        .into_iter()
        .map(|(_, q)| {
            (
                format!("question:{}", q.id),
                question_message(&q),
                q.status == Status::Pending,
            )
        });
    // Drafts are not among these: to the phone they would be open work.
    let conversations = conversation::list_in(&local.conversations)
        .into_iter()
        .map(|(_, c)| {
            (
                format!("conversation:{}", c.id),
                conversation_message(&c),
                c.status == ConvStatus::Open,
            )
        });
    let mut items: Vec<Item> = questions
        .chain(conversations)
        .map(|(key, message, open)| Item {
            key,
            digest: hex(&Sha256::digest(&message)),
            message,
            open,
            made_at: None,
        })
        .collect();
    // A broken file is skipped: the app writes it again with its next
    // refresh.
    if let Ok(Some(snapshot)) = repo_status::load(&repo_status::path_in(&local.state)) {
        items.push(Item {
            key: REPOS.into(),
            message: repos_and_drafts_message(&snapshot, state.drafts),
            // With the other part: a phone learns at once that it can ask
            // for the drafts.
            digest: format!("{} drafts {}", snapshot.digest(), state.drafts),
            open: true,
            made_at: Some(snapshot.at),
        });
    }
    if state.drafts {
        let drafts = conversation::drafts_in(&local.conversations);
        let message = drafts_message(&DraftList::new(&drafts, &state.done));
        items.push(Item {
            key: DRAFTS.into(),
            digest: hex(&Sha256::digest(&message)),
            message,
            open: true,
            made_at: None,
        });
    }
    items
}

/// Whether any phone is paired (the app fetches the repository details for
/// the phones only then).
pub fn has_peers() -> bool {
    pairing::peers_path()
        .and_then(|p| pairing::load_peers(&p).ok())
        .is_some_and(|peers| !peers.is_empty())
}

/// What one pass did for one phone.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct PeerReport {
    pub name: String,
    pub fingerprint: String,
    /// This desktop's receiving key was published (rotated, or the daily
    /// refresh).
    pub published_key: bool,
    /// The phone's actions applied, described.
    pub applied: Vec<String>,
    /// The phone's actions not applied, with why (the phone is told too).
    pub refused: Vec<String>,
    /// Objects in the phone's messages folder that did not verify or were
    /// replays; deleted.
    pub rejected: Vec<String>,
    /// What was sent: "question:q3", "conversation:t2", "repos" (the
    /// repository status), "drafts" (the list of the user's drafts) or
    /// "note".
    pub sent: Vec<String>,
    /// Items changed again within the second they were last sent; they go
    /// out with the next pass.
    pub deferred: Vec<String>,
    /// Why the pass stopped early.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PeerReport {
    /// One line for people, e.g. "sent question:q9; applied q9 answered".
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.published_key {
            parts.push("published this desktop's key".to_string());
        }
        if !self.applied.is_empty() {
            parts.push(format!("applied {}", self.applied.join("; ")));
        }
        if !self.refused.is_empty() {
            parts.push(format!("not applied: {}", self.refused.join("; ")));
        }
        if !self.sent.is_empty() {
            parts.push(format!("sent {}", self.sent.join(", ")));
        }
        if !self.rejected.is_empty() {
            parts.push(format!(
                "refused {} object(s) that did not verify",
                self.rejected.len()
            ));
        }
        if let Some(e) = &self.error {
            parts.push(format!("failed: {e}"));
        }
        if parts.is_empty() {
            "up to date".to_string()
        } else {
            parts.join("; ")
        }
    }
}

/// One pass for one phone: publish this desktop's receiving key if due,
/// apply the phone's messages, send what changed.
pub fn sync_peer<S: BlobStore>(
    store: S,
    peer: &Peer,
    me: &InstanceKey,
    keys: &ReceivingKeys,
    local: &Local,
    now: u64,
) -> PeerReport {
    let mut report = PeerReport {
        name: peer.name.clone(),
        fingerprint: peer.fingerprint.clone(),
        ..PeerReport::default()
    };
    if let Err(e) = sync_peer_in(store, peer, me, keys, local, now, &mut report) {
        report.error = Some(format!("{e:#}"));
    }
    report
}

fn sync_peer_in<S: BlobStore>(
    store: S,
    peer: &Peer,
    me: &InstanceKey,
    keys: &ReceivingKeys,
    local: &Local,
    now: u64,
    report: &mut PeerReport,
) -> Result<()> {
    let phone = peer.key()?;
    let id = short_id(&phone);
    crate::instance_key::create_dir_private(&local.state)?;
    let Some(_lock) = TryLock::new(&local.file("sync", &id, "lock"))? else {
        bail!("another phone sync is running");
    };
    let state_path = local.file("sync", &id, "json");
    let mut state = SyncState::load(&state_path)?;
    let mailbox = Mailbox::new(
        store,
        &peer.prefix,
        me,
        keys,
        phone,
        local.file("seen", &id, "json"),
    );

    // 1. This desktop's receiving key.
    let key = hex(&keys.current().key_id());
    if state.key.as_deref() != Some(key.as_str())
        || now.saturating_sub(state.key_at) >= REPUBLISH_AFTER
    {
        mailbox
            .publish_cert()
            .context("publishing this desktop's key")?;
        state.key = Some(key);
        state.key_at = now;
        state.save(&state_path)?;
        report.published_key = true;
    }

    // 2. What the user did on the phone.
    let mut notes = Vec::new();
    let mut refused = Vec::new();
    let mut applied = Vec::new();
    let received = mailbox
        .receive_each(now, |m| {
            let request = request_id(&m.plaintext);
            if request.as_ref().is_some_and(|r| state.is_done(r)) {
                // The phone asks again, so it missed the answer.
                state.resend_drafts();
                return state.save(&state_path);
            }
            let outcome = match Action::parse(&m.plaintext) {
                Ok(action) => {
                    if action == Action::WantDrafts {
                        state.resend_drafts();
                        state.save(&state_path)?;
                    }
                    apply(&action, local)?
                }
                Err(why) => Outcome::Refused(why),
            };
            if let Some(request) = request {
                let refused = match &outcome {
                    Outcome::Refused(why) => Some(sentence(why)),
                    Outcome::Applied(_) => None,
                };
                state.note_done(request, refused);
                state.save(&state_path)?;
            }
            match outcome {
                Outcome::Applied(what) => applied.push(what),
                Outcome::Refused(why) => {
                    notes.push(sentence(&format!("Not done on the desktop: {why}")));
                    refused.push(why);
                }
            }
            Ok(())
        })
        .context("taking the phone's messages");
    report.applied = applied;
    report.refused = refused;
    // When taking messages failed partway, what was applied before is still
    // confirmed to the phone below; the error is reported after that.
    let receive_error = match received {
        Ok(rejected) => {
            report.rejected = rejected;
            None
        }
        Err(e) => Some(e),
    };

    // 3. What changed here.
    let items = items(local, &state);
    let known: BTreeSet<&str> = items.iter().map(|i| i.key.as_str()).collect();
    let before = state.sent.len();
    state.sent.retain(|k, _| known.contains(k.as_str()));
    let pruned = state.sent.len() != before;
    let due: Vec<&Item> = items
        .iter()
        .filter(|i| i.due(state.sent.get(&i.key), now))
        .collect();
    if !due.is_empty() || !notes.is_empty() {
        let (cert, phone_key) = mailbox.peer_key(now).context(
            "the phone's receiving key (open the app on the phone so it publishes a current one)",
        )?;
        for note in &notes {
            mailbox.send_to(&cert, &phone_key, &text_message(note), now)?;
            report.sent.push("note".into());
        }
        for item in due {
            // The phone keeps the version sent last; two in one second
            // could arrive in either order.
            if state.sent.get(&item.key).is_some_and(|s| s.at >= now) {
                report.deferred.push(item.key.clone());
                continue;
            }
            mailbox.send_to(&cert, &phone_key, &item.message, now)?;
            state.sent.insert(
                item.key.clone(),
                Sent {
                    digest: item.digest.clone(),
                    at: now,
                },
            );
            state.save(&state_path)?;
            report.sent.push(item.key.clone());
        }
    }
    if pruned {
        state.save(&state_path)?;
    }
    match receive_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// `text` ending with a full stop (unless it ends with punctuation already).
fn sentence(text: &str) -> String {
    let text = text.trim_end();
    if text.ends_with(['.', '!', '?']) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

/// One pass for every paired phone, with the app's files and the bucket
/// in `s3.json`. Without paired phones there is nothing to do.
pub fn sync_all() -> Result<Vec<PeerReport>> {
    let peers_path = pairing::peers_path().context("no data directory")?;
    let peers = pairing::load_peers(&peers_path)?;
    if peers.is_empty() {
        return Ok(Vec::new());
    }
    let local = Local::default_dirs()?;
    let config_path = S3Config::path().context("no data directory")?;
    let config = S3Config::load(&config_path)
        .context("the bucket settings (Settings → Phone pairing… in ghvisualize)")?;
    let store = S3Store::new(&config)?;
    let me = InstanceKey::load_or_create()?;
    let keys = ReceivingKeys::load_or_rotate(&me)?;
    let now = sealed::now();
    Ok(peers
        .iter()
        .map(|peer| sync_peer(&store, peer, &me, &keys, &local, now))
        .collect())
}

/// A lock file that is taken or not, without waiting: a sync that finds
/// another one running skips its pass.
struct TryLock(PathBuf);

impl TryLock {
    fn new(path: &Path) -> Result<Option<Self>> {
        for _ in 0..2 {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => return Ok(Some(Self(path.to_path_buf()))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = fs::metadata(path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > STALE_LOCK);
                    if !stale {
                        return Ok(None);
                    }
                    let _ = fs::remove_file(path);
                }
                Err(e) => return Err(e).with_context(|| format!("locking {}", path.display())),
            }
        }
        Ok(None)
    }
}

impl Drop for TryLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dropbox::DirStore;
    use crate::question::{Choice, TextAnswer};
    use crate::repo_status::{
        Checks, CloneSnap, CommitSnap, Mergeable, PrSnap, RepoSnap, ReviewState,
    };

    const T: u64 = 1_800_000_000;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ghvisualize-phone-sync-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A desktop with its own questions and conversations, a phone, and a
    /// folder as the bucket between them.
    struct World {
        root: PathBuf,
        local: Local,
        desktop: InstanceKey,
        phone: InstanceKey,
        phone_keys: ReceivingKeys,
        peer: Peer,
    }

    const PREFIX: &str = "ghvisualize/0011";

    impl World {
        fn new(name: &str) -> Self {
            let root = scratch(name);
            let local = Local {
                questions: root.join("questions"),
                conversations: root.join("conversations"),
                state: root.join("instance"),
            };
            let desktop = InstanceKey::load_or_create_in(&local.state).unwrap();
            let phone = InstanceKey::load_or_create_in(&root.join("phone")).unwrap();
            let phone_keys =
                ReceivingKeys::load_or_rotate_in(&root.join("phone/kem"), &phone, T).unwrap();
            let peer = Peer {
                name: "Phone".into(),
                public_key: phone.public().to_line("").trim().to_string(),
                fingerprint: phone.public().fingerprint(),
                prefix: PREFIX.into(),
                paired_at: "2027-01-15T08:00:00Z".into(),
            };
            Self {
                root,
                local,
                desktop,
                phone,
                phone_keys,
                peer,
            }
        }

        fn store(&self) -> DirStore {
            DirStore::new(self.root.join("bucket"))
        }

        fn desktop_keys(&self, now: u64) -> ReceivingKeys {
            ReceivingKeys::load_or_rotate_in(&self.local.state.join("kem"), &self.desktop, now)
                .unwrap()
        }

        fn sync(&self, now: u64) -> PeerReport {
            let keys = self.desktop_keys(now);
            sync_peer(
                self.store(),
                &self.peer,
                &self.desktop,
                &keys,
                &self.local,
                now,
            )
        }

        fn phone_mailbox(&self) -> Mailbox<'_, DirStore> {
            Mailbox::new(
                self.store(),
                PREFIX,
                &self.phone,
                &self.phone_keys,
                self.desktop.public().clone(),
                self.root.join("phone/seen.json"),
            )
        }

        /// What the phone takes from its inbox, as JSON.
        fn phone_receives(&self, now: u64) -> Vec<serde_json::Value> {
            let got = self.phone_mailbox().receive(now).unwrap();
            assert!(got.rejected.is_empty(), "{:?}", got.rejected);
            got.messages
                .iter()
                .map(|m| serde_json::from_slice(&m.plaintext).unwrap())
                .collect()
        }

        /// The phone sends JSON as the app's Envelope.encode() writes it.
        fn phone_sends(&self, json: &str, now: u64) {
            self.phone_mailbox().send(json.as_bytes(), now).unwrap();
        }

        fn question(&self, id: &str) -> Question {
            question::load(&self.local.questions.join(format!("{id}.json")))
                .unwrap()
                .unwrap()
        }

        fn conversation(&self, id: &str) -> Conversation {
            conversation::load(&self.local.conversations.join(format!("{id}.json")))
                .unwrap()
                .unwrap()
        }

        fn add_question(&self, id: &str, status: Status) {
            let mut q = Question {
                id: id.into(),
                title: format!("Question {id}"),
                body: "Keep the lock?".into(),
                asked_by: "bot".into(),
                options: ["Keep", "Split"]
                    .iter()
                    .map(|l| Choice {
                        label: l.to_string(),
                        ..Choice::default()
                    })
                    .collect(),
                text: TextAnswer::Optional,
                status,
                created_at: "2027-01-15T08:00:00Z".into(),
                ..Question::default()
            };
            question::save(&self.local.questions.join(format!("{id}.json")), &mut q).unwrap();
        }

        fn save_repos(&self, snapshot: &Snapshot) {
            repo_status::save(&repo_status::path_in(&self.local.state), snapshot).unwrap();
        }

        fn add_conversation(&self, id: &str, status: ConvStatus) {
            let mut c = Conversation {
                id: id.into(),
                title: format!("Task {id}"),
                kind: ConvKind::Task,
                status,
                // Before now, when a note from the phone starts one: they
                // are listed by when they were started.
                created_at: "2026-01-15T08:00:00Z".into(),
                ..Conversation::default()
            };
            c.add(Author::User, "", "Please do it");
            c.add(Author::Agent, "bot", "Done.");
            conversation::save(&self.local.conversations.join(format!("{id}.json")), &mut c)
                .unwrap();
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn keys_of(messages: &[serde_json::Value]) -> Vec<String> {
        messages
            .iter()
            .map(|m| match m["type"].as_str().unwrap() {
                "question" => format!("question:{}", m["question"]["id"].as_str().unwrap()),
                "conversation" => {
                    format!("conversation:{}", m["conversation"]["id"].as_str().unwrap())
                }
                other => other.to_string(),
            })
            .collect()
    }

    /// The message about `key` among those received (several sent in the
    /// same second arrive in any order).
    fn find<'a>(messages: &'a [serde_json::Value], key: &str) -> &'a serde_json::Value {
        let keys = keys_of(messages);
        let i = keys
            .iter()
            .position(|k| k == key)
            .unwrap_or_else(|| panic!("no {key} in {keys:?}"));
        &messages[i]
    }

    /// A repository status with every field, as in the phone app's
    /// `ReposTest` (which parses [`REPOS_VECTOR`]).
    fn sample_snapshot() -> Snapshot {
        Snapshot {
            at: 1_800_000_000,
            repos: vec![
                RepoSnap {
                    name: "o/app".into(),
                    url: "https://github.com/o/app".into(),
                    path: "/home/u/src/app".into(),
                    fetched_at: 1_799_999_990,
                    error: None,
                    default_branch: "master".into(),
                    open_prs: 2,
                    prs: vec![
                        PrSnap {
                            number: 7,
                            title: "Fix the \"flaky\" test ✓".into(),
                            author: "alice".into(),
                            draft: false,
                            review: Some(ReviewState::ChangesRequested),
                            checks: Some(Checks::Failure),
                            mergeable: Mergeable::Mergeable,
                            branch: "fix-flaky".into(),
                            updated_at: 1_799_990_000,
                        },
                        PrSnap {
                            number: 8,
                            title: "Bump serde".into(),
                            author: "dependabot[bot]".into(),
                            draft: true,
                            review: None,
                            checks: None,
                            mergeable: Mergeable::Conflicting,
                            branch: "deps".into(),
                            updated_at: 1_799_980_000,
                        },
                    ],
                    commits: vec![CommitSnap {
                        oid: "f728ddc01234".into(),
                        title: "Select and copy text".into(),
                        author: "sigsegv".into(),
                        at: 1_799_970_000,
                        checks: Some(Checks::Success),
                    }],
                    local: Some(CloneSnap {
                        branch: "master".into(),
                        upstream: Some("origin/master".into()),
                        ahead: 1,
                        behind: 2,
                        dirty: 3,
                        last_fetch: Some(1_799_900_000),
                        error: None,
                    }),
                },
                RepoSnap {
                    name: "ghe.example.com:o/lib".into(),
                    url: "https://ghe.example.com/o/lib".into(),
                    path: "/home/u/src/lib".into(),
                    fetched_at: 1_799_999_990,
                    error: Some("HTTP 502".into()),
                    open_prs: 4,
                    local: Some(CloneSnap {
                        error: Some("not a git repository".into()),
                        ..CloneSnap::default()
                    }),
                    ..RepoSnap::default()
                },
            ],
        }
    }

    /// [`sample_snapshot`] as the phone gets it, byte for byte. The phone
    /// app's `ReposTest` has the same string.
    const REPOS_VECTOR: &str = concat!(
        r#"{"v":1,"type":"repos","repos":{"at":1800000000,"repos":["#,
        r#"{"name":"o/app","url":"https://github.com/o/app","path":"/home/u/src/app","#,
        r#""fetched_at":1799999990,"default_branch":"master","open_prs":2,"prs":["#,
        r#"{"number":7,"title":"Fix the \"flaky\" test ✓","author":"alice","#,
        r#""review":"changes-requested","checks":"failure","mergeable":"mergeable","#,
        r#""branch":"fix-flaky","updated_at":1799990000},"#,
        r#"{"number":8,"title":"Bump serde","author":"dependabot[bot]","draft":true,"#,
        r#""mergeable":"conflicting","branch":"deps","updated_at":1799980000}],"#,
        r#""commits":[{"oid":"f728ddc01234","title":"Select and copy text","#,
        r#""author":"sigsegv","at":1799970000,"checks":"success"}],"#,
        r#""local":{"branch":"master","upstream":"origin/master","ahead":1,"behind":2,"#,
        r#""dirty":3,"last_fetch":1799900000}},"#,
        r#"{"name":"ghe.example.com:o/lib","url":"https://ghe.example.com/o/lib","#,
        r#""path":"/home/u/src/lib","fetched_at":1799999990,"error":"HTTP 502","#,
        r#""open_prs":4,"prs":[],"commits":[],"#,
        r#""local":{"branch":"","ahead":0,"behind":0,"dirty":0,"error":"not a git repository"}}]}}"#,
    );

    #[test]
    fn the_repository_status_is_an_envelope() {
        let message = repos_message(&sample_snapshot());
        assert_eq!(String::from_utf8(message.clone()).unwrap(), REPOS_VECTOR);
        // And it reads back the same.
        let v: serde_json::Value = serde_json::from_slice(&message).unwrap();
        let back: Snapshot = serde_json::from_value(v["repos"].clone()).unwrap();
        assert_eq!(back, sample_snapshot());
    }

    #[test]
    fn the_repository_status_goes_out_when_it_changes() {
        let w = World::new("repos");
        w.phone_mailbox().publish_cert().unwrap();
        // No status saved yet (no refresh since a phone was paired).
        assert!(w.sync(T).sent.is_empty());

        let mut s = sample_snapshot();
        s.at = T;
        w.save_repos(&s);
        assert_eq!(w.sync(T + 1).sent, vec!["repos"]);
        let got = w.phone_receives(T + 2);
        assert_eq!(keys_of(&got), vec!["repos"]);
        assert_eq!(
            got[0]["repos"]["repos"][0]["prs"][1]["mergeable"],
            "conflicting"
        );

        // The next refresh found the same: not sent again.
        s.at = T + 900;
        s.repos[0].fetched_at = T + 899;
        w.save_repos(&s);
        assert!(w.sync(T + 901).sent.is_empty());

        // A pull request's CI finished: sent.
        s.at = T + 1800;
        s.repos[0].prs[0].checks = Some(Checks::Success);
        w.save_repos(&s);
        assert_eq!(w.sync(T + 1801).sent, vec!["repos"]);
        let got = w.phone_receives(T + 1802);
        assert_eq!(got[0]["repos"]["repos"][0]["prs"][0]["checks"], "success");
        assert_eq!(got[0]["repos"]["at"], T + 1800);

        // Unchanged for an hour: the newest goes out once, so the phone
        // shows how current it is.
        s.at = T + 1801 + REPOS_HEARTBEAT;
        w.save_repos(&s);
        assert!(w.sync(T + 1800 + REPOS_HEARTBEAT).sent.is_empty());
        assert_eq!(w.sync(T + 1801 + REPOS_HEARTBEAT).sent, vec!["repos"]);
        assert!(w.sync(T + 1801 + 3 * REPOS_HEARTBEAT).sent.is_empty());
        let got = w.phone_receives(T + 1802 + REPOS_HEARTBEAT);
        assert_eq!(got[0]["repos"]["at"], T + 1801 + REPOS_HEARTBEAT);

        // A broken file is skipped, not an error.
        fs::write(repo_status::path_in(&w.local.state), "{").unwrap();
        let r = w.sync(T + 9000);
        assert_eq!((r.error, r.sent.len()), (None, 0));
        // Gone, then back: sent again.
        s.at = T + 9001;
        w.save_repos(&s);
        assert_eq!(w.sync(T + 9002).sent, vec!["repos"]);
    }

    #[test]
    fn messages_for_the_phone_are_envelopes() {
        assert_eq!(
            String::from_utf8(text_message("hi \"there\"")).unwrap(),
            r#"{"v":1,"type":"text","body":"hi \"there\""}"#
        );
        let q = Question {
            id: "q9".into(),
            title: "Test".into(),
            ..Question::default()
        };
        let v: serde_json::Value = serde_json::from_slice(&question_message(&q)).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["type"], "question");
        // The question exactly as the app stores it.
        assert_eq!(v["question"], serde_json::to_value(&q).unwrap());
        assert_eq!(v["question"]["status"], "pending");
        assert_eq!(v["question"]["text"], "optional");
        let c = Conversation {
            id: "t3".into(),
            ..Conversation::default()
        };
        let v: serde_json::Value = serde_json::from_slice(&conversation_message(&c)).unwrap();
        assert_eq!(v["type"], "conversation");
        assert_eq!(v["conversation"]["kind"], "question");
        assert_eq!(v.as_object().unwrap().len(), 3);
    }

    /// The phone's messages as its Envelope.encode() writes them
    /// (kotlinx.serialization: encodeDefaults, no explicit nulls, fields in
    /// declaration order).
    #[test]
    fn the_phones_messages_parse() {
        let parse = |s: &str| Action::parse(s.as_bytes());
        assert_eq!(
            parse(
                r#"{"v":1,"type":"answer","question_id":"q9","status":"answered","choices":["Yes, it works"],"text":""}"#
            ),
            Ok(Action::Answer {
                question: "q9".into(),
                status: Status::Answered,
                choices: vec!["Yes, it works".into()],
                text: String::new(),
            })
        );
        assert_eq!(
            parse(
                r#"{"v":1,"type":"answer","question_id":"q3","status":"declined","choices":[],"text":"you decide"}"#
            ),
            Ok(Action::Answer {
                question: "q3".into(),
                status: Status::Declined,
                choices: vec![],
                text: "you decide".into(),
            })
        );
        assert_eq!(
            parse(r#"{"v":1,"type":"reply","body":"And the tests?","conversation_id":"t35"}"#),
            Ok(Action::Reply {
                conversation: "t35".into(),
                body: "And the tests?".into(),
            })
        );
        assert_eq!(
            parse(r#"{"v":1,"type":"dismiss","conversation_id":"t35"}"#),
            Ok(Action::Dismiss {
                conversation: "t35".into()
            })
        );
        assert_eq!(
            parse(r#"{"v":1,"type":"text","body":"Look at the CI"}"#),
            Ok(Action::Note {
                body: "Look at the CI".into()
            })
        );
        // The phone app's own vectors (EnvelopeTest.phone_messages_encode_as_documented).
        assert_eq!(
            parse(
                r#"{"v":1,"type":"answer","question_id":"q3","status":"answered","choices":["SQLite"],"text":"because"}"#
            ),
            Ok(Action::Answer {
                question: "q3".into(),
                status: Status::Answered,
                choices: vec!["SQLite".into()],
                text: "because".into(),
            })
        );
        assert_eq!(
            parse(r#"{"v":1,"type":"reply","body":"and tests?","conversation_id":"t2"}"#),
            Ok(Action::Reply {
                conversation: "t2".into(),
                body: "and tests?".into(),
            })
        );
        assert_eq!(
            parse(r#"{"v":1,"type":"dismiss","conversation_id":"t2"}"#),
            Ok(Action::Dismiss {
                conversation: "t2".into()
            })
        );
        assert_eq!(
            parse(r#"{"v":1,"type":"text","body":"hi"}"#),
            Ok(Action::Note { body: "hi".into() })
        );
        // Like the phone: what is not an envelope is a text.
        assert_eq!(
            parse("plain words"),
            Ok(Action::Note {
                body: "plain words".into()
            })
        );
        // Envelopes that make no sense here.
        assert!(parse(r#"{"v":1,"type":"answer","question_id":"q1","status":"pending"}"#).is_err());
        assert!(parse(r#"{"v":1,"type":"reply","conversation_id":"t1"}"#).is_err());
        assert!(parse(r#"{"v":1,"type":"dismiss"}"#).is_err());
        assert!(parse(r#"{"v":2,"type":"teleport"}"#).is_err());
    }

    #[test]
    fn open_items_go_to_the_phone_and_its_actions_come_back() {
        let w = World::new("roundtrip");
        w.add_question("q1", Status::Answered); // history: not sent
        w.add_question("q2", Status::Pending);
        w.add_conversation("t1", ConvStatus::Dismissed); // history: not sent
        w.add_conversation("t2", ConvStatus::Open);

        // The phone has not published a key yet: the desktop publishes its
        // own, then cannot send, and says so.
        let r = w.sync(T);
        assert!(r.published_key);
        assert!(
            r.error.as_deref().unwrap().contains("open the app"),
            "{r:?}"
        );
        assert!(r.sent.is_empty());

        w.phone_mailbox().publish_cert().unwrap();
        let r = w.sync(T + 1);
        assert_eq!(r.error, None);
        assert!(!r.published_key);
        assert_eq!(r.sent, vec!["question:q2", "conversation:t2"]);
        let got = w.phone_receives(T + 2);
        assert_eq!(got.len(), 2);
        let q2 = find(&got, "question:q2");
        assert_eq!(q2["question"]["options"][1]["label"], "Split");
        let t2 = find(&got, "conversation:t2");
        assert_eq!(t2["conversation"]["messages"][1]["name"], "bot");

        // Nothing changed: nothing sent.
        let r = w.sync(T + 3);
        assert_eq!(
            r,
            PeerReport {
                name: "Phone".into(),
                fingerprint: w.peer.fingerprint.clone(),
                ..PeerReport::default()
            }
        );
        assert_eq!(r.summary(), "up to date");

        // The user answers q2, asks further in t2 and sends a note.
        w.phone_sends(
            r#"{"v":1,"type":"answer","question_id":"q2","status":"answered","choices":["Split"],"text":" because "}"#,
            T + 4,
        );
        w.phone_sends(
            r#"{"v":1,"type":"reply","body":"Also the docs","conversation_id":"t2"}"#,
            T + 5,
        );
        w.phone_sends(
            r#"{"v":1,"type":"text","body":"Check the CI\nand report"}"#,
            T + 6,
        );
        let r = w.sync(T + 10);
        assert_eq!(r.error, None, "{r:?}");
        assert_eq!(
            r.applied,
            vec!["q2 answered: Split", "replied in t2", "note: started t3"]
        );
        let q = w.question("q2");
        assert_eq!(q.status, Status::Answered);
        let a = q.answer.unwrap();
        assert_eq!(
            (a.choices, a.text.as_str()),
            (vec!["Split".to_string()], "because")
        );
        let t2 = w.conversation("t2");
        let last = t2.last().unwrap();
        assert_eq!(
            (last.from, last.body.as_str()),
            (Author::User, "Also the docs")
        );
        assert!(t2.waiting_for_agent());
        let t3 = w.conversation("t3");
        assert_eq!(
            (t3.kind, t3.title.as_str()),
            (ConvKind::Question, "Check the CI")
        );
        assert!(t3.waiting_for_agent() && t3.to.is_empty());

        // The phone gets the answered question (no longer open, but it had
        // it), the conversation with the reply, and the new one.
        assert_eq!(
            r.sent,
            vec!["question:q2", "conversation:t2", "conversation:t3"]
        );
        let got = w.phone_receives(T + 11);
        let q2 = find(&got, "question:q2");
        assert_eq!(q2["question"]["status"], "answered");
        assert_eq!(q2["question"]["answer"]["choices"][0], "Split");

        // Answering again, or what does not fit, is refused, and the phone
        // is told why.
        w.add_question("q4", Status::Pending);
        w.phone_sends(r#"{"v":1,"type":"answer","question_id":"q2","status":"declined","choices":[],"text":""}"#, T + 12);
        w.phone_sends(r#"{"v":1,"type":"answer","question_id":"q4","status":"answered","choices":["Maybe"],"text":""}"#, T + 13);
        w.phone_sends(r#"{"v":1,"type":"answer","question_id":"q99","status":"answered","choices":[],"text":"x"}"#, T + 14);
        w.phone_sends(
            r#"{"v":1,"type":"reply","body":"hello?","conversation_id":"t1"}"#,
            T + 15,
        );
        let r = w.sync(T + 20);
        assert_eq!(r.applied, Vec::<String>::new());
        assert_eq!(r.refused.len(), 4, "{r:?}");
        assert!(r.refused[0].contains("q2 is already answered"), "{r:?}");
        assert!(
            r.refused[1].contains("\"Maybe\" is not one of the options"),
            "{r:?}"
        );
        assert!(r.refused[2].contains("no question q99"), "{r:?}");
        assert!(r.refused[3].contains("t1 was dismissed") && r.refused[3].contains("hello?"));
        assert_eq!(w.question("q2").answer.unwrap().choices, vec!["Split"]);
        assert_eq!(w.question("q4").status, Status::Pending);
        assert_eq!(w.conversation("t1").messages.len(), 2);
        let got = w.phone_receives(T + 21);
        let notes: Vec<&str> = got
            .iter()
            .filter(|m| m["type"] == "text")
            .map(|m| m["body"].as_str().unwrap())
            .collect();
        assert_eq!(notes.len(), 4);
        assert!(
            notes
                .iter()
                .any(|n| *n == "Not done on the desktop: q2 is already answered."),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.ends_with("\"Maybe\" is not one of the options.")),
            "{notes:?}"
        );
        assert_eq!(find(&got, "question:q4")["question"]["status"], "pending");
        assert_eq!(got.len(), 5);

        // Dismissing on the phone closes it here; its final state goes out
        // once.
        w.phone_sends(r#"{"v":1,"type":"dismiss","conversation_id":"t2"}"#, T + 22);
        let r = w.sync(T + 25);
        assert_eq!(r.applied, vec!["dismissed t2"]);
        assert_eq!(r.sent, vec!["conversation:t2"]);
        assert_eq!(w.conversation("t2").status, ConvStatus::Dismissed);
        assert_eq!(
            w.phone_receives(T + 26)[0]["conversation"]["status"],
            "dismissed"
        );
        assert!(w.sync(T + 30).sent.is_empty());
    }

    /// A phone app from before drafts never asks for them.
    #[test]
    fn drafts_stay_on_the_desktop_unless_the_phone_asks() {
        let w = World::new("drafts");
        w.phone_mailbox().publish_cert().unwrap();
        w.add_conversation("t1", ConvStatus::Draft);
        let path = w.local.conversations.join("t1.json");
        let r = w.sync(T);
        assert_eq!(r.error, None);
        assert!(r.sent.is_empty() && r.deferred.is_empty(), "{r:?}");

        // The phone cannot act on it either; it only learns why.
        let before = fs::read(&path).unwrap();
        w.phone_sends(
            r#"{"v":1,"type":"reply","body":"More","conversation_id":"t1"}"#,
            T + 1,
        );
        w.phone_sends(r#"{"v":1,"type":"dismiss","conversation_id":"t1"}"#, T + 2);
        let r = w.sync(T + 3);
        assert_eq!(r.error, None);
        assert!(r.applied.is_empty(), "{r:?}");
        assert_eq!(r.refused.len(), 2, "{r:?}");
        assert!(
            r.refused.iter().all(|x| x.contains("t1 is a draft")),
            "{r:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        let got = w.phone_receives(T + 10);
        assert_eq!(keys_of(&got), ["text", "text"]);
        for text in ["Please do it", "Task t1"] {
            assert!(!format!("{got:?}").contains(text), "{got:?}");
        }

        // Sent to the agents, it goes to the phone like any new one.
        conversation::activate(&path, &w.conversation("t1").rev()).unwrap();
        let r = w.sync(T + 20);
        assert_eq!(r.sent, ["conversation:t1"]);
        let got = w.phone_receives(T + 21);
        assert_eq!(got[0]["conversation"]["status"], "open");
    }

    /// A list with every field, as in the phone app's `DraftsTest` (which
    /// parses [`DRAFTS_VECTOR`]).
    fn sample_drafts() -> DraftList {
        DraftList {
            list: vec![
                phone_drafts::DraftSnap {
                    id: "t5".into(),
                    rev: "0f1e2d3c4b5a69788796a5b4c3d2e1f0".into(),
                    kind: ConvKind::Task,
                    title: "Split the \"net\" lock ✓".into(),
                    to: "claude".into(),
                    context: Some(crate::question::QuestionContext {
                        host: "github.com".into(),
                        owner: "o".into(),
                        name: "app".into(),
                        path: "/home/u/src/app".into(),
                        pr: Some(42),
                        refs: vec![question::FileRef::parse("src/net.rs:80-95").unwrap()],
                    }),
                    text: "Split the lock\nand test it".into(),
                    cut: true,
                    attachments: vec!["/home/u/shot.png".into()],
                    saved_at: "2027-01-15T08:00:00Z".into(),
                },
                phone_drafts::DraftSnap {
                    id: "t6".into(),
                    rev: "00112233445566778899aabbccddeeff".into(),
                    title: "Why?".into(),
                    text: "Why?".into(),
                    saved_at: "2027-01-15T08:01:00Z".into(),
                    ..Default::default()
                },
            ],
            more: 3,
            done: vec![
                Done {
                    request: "aaaa1111bbbb2222".into(),
                    refused: None,
                },
                Done {
                    request: "cccc3333dddd4444".into(),
                    refused: Some("A draft was not sent.".into()),
                },
            ],
        }
    }

    /// [`sample_drafts`] as the phone gets it, byte for byte. The phone
    /// app's `DraftsTest` has the same string.
    const DRAFTS_VECTOR: &str = concat!(
        r#"{"v":1,"type":"drafts","drafts":{"list":["#,
        r#"{"id":"t5","rev":"0f1e2d3c4b5a69788796a5b4c3d2e1f0","kind":"task","#,
        r#""title":"Split the \"net\" lock ✓","to":"claude","#,
        r#""context":{"host":"github.com","owner":"o","name":"app","path":"/home/u/src/app","#,
        r#""pr":42,"refs":[{"path":"src/net.rs","start_line":80,"line":95}]},"#,
        r#""text":"Split the lock\nand test it","cut":true,"attachments":["/home/u/shot.png"],"#,
        r#""saved_at":"2027-01-15T08:00:00Z"},"#,
        r#"{"id":"t6","rev":"00112233445566778899aabbccddeeff","kind":"question","#,
        r#""title":"Why?","text":"Why?","saved_at":"2027-01-15T08:01:00Z"}],"more":3,"#,
        r#""done":[{"request":"aaaa1111bbbb2222"},"#,
        r#"{"request":"cccc3333dddd4444","refused":"A draft was not sent."}]}}"#,
    );

    #[test]
    fn the_drafts_are_an_envelope() {
        let message = drafts_message(&sample_drafts());
        assert_eq!(String::from_utf8(message.clone()).unwrap(), DRAFTS_VECTOR);
        let v: serde_json::Value = serde_json::from_slice(&message).unwrap();
        let back: DraftList = serde_json::from_value(v["drafts"].clone()).unwrap();
        assert_eq!(back, sample_drafts());

        // The repository status is as before, with one field more, which
        // older phones ignore.
        let message = repos_and_drafts_message(&sample_snapshot(), false);
        assert_eq!(
            String::from_utf8(message).unwrap(),
            format!(
                r#"{},"drafts_on":false}}"#,
                REPOS_VECTOR.strip_suffix('}').unwrap()
            )
        );
    }

    /// The phone's messages about drafts, byte for byte as the phone app's
    /// `DraftsTest` has them, and what they mean here.
    #[test]
    fn the_phones_draft_messages_parse() {
        let draft = || DraftRef {
            id: "t5".into(),
            rev: "0f1e2d3c4b5a69788796a5b4c3d2e1f0".into(),
        };
        let vectors = [
            (r#"{"v":1,"type":"drafts-on"}"#, None),
            (
                r#"{"v":1,"type":"draft-save","body":"Fix it","request":"aaaa1111bbbb2222","kind":"task","repo":"o/app","clone":"app2","send":false}"#,
                Some(DraftAction::New {
                    kind: ConvKind::Task,
                    text: "Fix it".into(),
                    repo: Some(RepoRef {
                        name: "o/app".into(),
                        clone: Some("app2".into()),
                    }),
                    send: false,
                }),
            ),
            (
                r#"{"v":1,"type":"draft-save","body":"Why?","request":"aaaa1111bbbb2222","kind":"question","send":true}"#,
                Some(DraftAction::New {
                    kind: ConvKind::Question,
                    text: "Why?".into(),
                    repo: None,
                    send: true,
                }),
            ),
            (
                r#"{"v":1,"type":"draft-save","body":"Fix\nboth","conversation_id":"t5","request":"aaaa1111bbbb2222","rev":"0f1e2d3c4b5a69788796a5b4c3d2e1f0","kind":"task","send":false}"#,
                Some(DraftAction::Edit {
                    draft: draft(),
                    kind: ConvKind::Task,
                    text: "Fix\nboth".into(),
                    send: false,
                }),
            ),
            (
                r#"{"v":1,"type":"draft-send","conversation_id":"t5","request":"aaaa1111bbbb2222","rev":"0f1e2d3c4b5a69788796a5b4c3d2e1f0"}"#,
                Some(DraftAction::Send(draft())),
            ),
            (
                r#"{"v":1,"type":"draft-delete","conversation_id":"t5","request":"aaaa1111bbbb2222","rev":"0f1e2d3c4b5a69788796a5b4c3d2e1f0"}"#,
                Some(DraftAction::Delete(draft())),
            ),
        ];
        for (json, action) in vectors {
            let want = match action {
                None => Action::WantDrafts,
                Some(action) => Action::Draft {
                    request: "aaaa1111bbbb2222".into(),
                    action,
                },
            };
            assert_eq!(Action::parse(json.as_bytes()), Ok(want), "{json}");
        }
        for bad in [
            r#"{"type":"draft-save","body":"x","kind":"task"}"#,
            r#"{"type":"draft-save","body":"x","kind":"task","request":"a b c d e"}"#,
            r#"{"type":"draft-save","body":"x","kind":"poem","request":"aaaa1111"}"#,
            r#"{"type":"draft-save","body":"x","kind":"task","request":"aaaa1111","conversation_id":"t5"}"#,
            r#"{"type":"draft-send","request":"aaaa1111","rev":"00"}"#,
            r#"{"type":"draft-delete","request":"aaaa1111","conversation_id":"t5"}"#,
            // What cannot be read must not become a note: notes go to the
            // agents.
            r#"{"type":"draft-save","body":"x","kind":"task","request":"aaaa1111","send":"yes"}"#,
            r#"{"type":"draft-save","body":["x"],"request":"aaaa1111"}"#,
        ] {
            let parsed = Action::parse(bad.as_bytes());
            assert!(parsed.is_err(), "{bad}: {parsed:?}");
        }
    }

    /// The text of the drafts in the following tests: no report may have it,
    /// since `ghvisualize-agent phone-sync` prints reports.
    const SECRET: &str = "Rewrite the parser";

    impl World {
        /// A world with a paired phone that asked for the drafts, and the
        /// draft `t1`, with a file, a title of its own and a pull request.
        fn with_draft(name: &str) -> Self {
            let w = World::new(name);
            w.phone_mailbox().publish_cert().unwrap();
            let context = crate::question::QuestionContext {
                owner: "o".into(),
                name: "app".into(),
                path: "/src/app".into(),
                pr: Some(7),
                ..Default::default()
            };
            let mut c = Conversation::compose(
                ConvKind::Task,
                "Parser",
                "claude",
                Some(context),
                SECRET,
                &["/a/shot.png".into()],
            )
            .unwrap();
            c.status = ConvStatus::Draft;
            conversation::add_new(&w.local.conversations, c).unwrap();
            assert!(w.sync(T - 1).sent.is_empty());
            w.phone_sends(r#"{"v":1,"type":"drafts-on"}"#, T);
            assert_eq!(w.sync(T).sent, ["drafts"]);
            w
        }

        /// The newest list of drafts among what the phone got.
        fn drafts_on_phone(&self, now: u64) -> DraftList {
            let got = self.phone_receives(now);
            let last = got.iter().rfind(|m| m["type"] == "drafts");
            serde_json::from_value(last.expect("a list")["drafts"].clone()).unwrap()
        }

        fn draft_ids(&self) -> Vec<String> {
            conversation::drafts_in(&self.local.conversations)
                .into_iter()
                .map(|(_, c)| c.id)
                .collect()
        }

        fn agents_see(&self) -> Vec<String> {
            conversation::list_in(&self.local.conversations)
                .into_iter()
                .map(|(_, c)| c.id)
                .collect()
        }

        /// The phone changes, sends or deletes the draft `id` as it has it
        /// in the version `rev`.
        fn phone_draft(&self, kind: &str, request: &str, id: &str, rev: &str, now: u64) {
            let more = match kind {
                "draft-save" => format!(r#","body":"{SECRET} from the phone","kind":"question""#),
                _ => String::new(),
            };
            self.phone_sends(
                &format!(
                    r#"{{"v":1,"type":"{kind}","conversation_id":"{id}","request":"{request}","rev":"{rev}"{more}}}"#
                ),
                now,
            );
        }
    }

    #[test]
    fn a_phone_asks_for_the_drafts_when_the_desktop_offers_them() {
        let w = World::new("offer");
        w.phone_mailbox().publish_cert().unwrap();
        w.add_conversation("t1", ConvStatus::Draft);
        let mut s = sample_snapshot();
        s.at = T;
        w.save_repos(&s);
        // What was sent before this version had drafts for phones.
        assert_eq!(w.sync(T).sent, ["repos"]);
        let id = short_id(w.phone.public());
        let state = w.local.file("sync", &id, "json");
        let mut old: serde_json::Value =
            serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
        old["sent"]["repos"]["digest"] = s.digest().into();
        old.as_object_mut().unwrap().remove("drafts");
        old.as_object_mut().unwrap().remove("done");
        fs::write(&state, old.to_string()).unwrap();

        // The offer goes out at once, and only once; no drafts yet.
        assert_eq!(w.sync(T + 1).sent, ["repos"]);
        assert!(w.sync(T + 2).sent.is_empty());
        let got = w.phone_receives(T + 3);
        assert_eq!(keys_of(&got), ["repos", "repos"]);
        assert_eq!(got[1]["drafts_on"], false);

        w.phone_sends(r#"{"v":1,"type":"drafts-on"}"#, T + 4);
        let r = w.sync(T + 4);
        assert_eq!(r.sent, ["repos", "drafts"]);
        assert!(r.refused.is_empty() && r.error.is_none(), "{r:?}");
        let got = w.phone_receives(T + 5);
        assert_eq!(find(&got, "repos")["drafts_on"], true);
        let drafts = &find(&got, "drafts")["drafts"];
        assert_eq!(drafts["list"][0]["id"], "t1");
        assert!(w.sync(T + 6).sent.is_empty());
        // Asking again gets them again (the phone may have lost them).
        w.phone_sends(r#"{"v":1,"type":"drafts-on"}"#, T + 7);
        assert_eq!(w.sync(T + 7).sent, ["drafts"]);
    }

    #[test]
    fn a_phone_writes_changes_sends_and_deletes_drafts() {
        let w = World::with_draft("phone-drafts");
        let list = w.drafts_on_phone(T + 1);
        assert_eq!((list.list.len(), list.more, list.done.len()), (1, 0, 0));
        let d = &list.list[0];
        assert_eq!((d.id.as_str(), d.text.as_str()), ("t1", SECRET));
        assert_eq!(d.attachments, ["/a/shot.png"]);
        assert_eq!(d.context.as_ref().unwrap().pr, Some(7));

        // Changed: the file, the title and what it is about stay.
        w.phone_draft("draft-save", "aaaa0001", "t1", &d.rev, T + 2);
        let r = w.sync(T + 2);
        assert_eq!(r.applied, ["changed a draft"]);
        assert_eq!(r.sent, ["drafts"]);
        let c = w.conversation("t1");
        assert_eq!((c.status, c.kind), (ConvStatus::Draft, ConvKind::Question));
        assert_eq!((c.title.as_str(), c.to.as_str()), ("Parser", "claude"));
        assert_eq!(c.messages.len(), 1);
        assert_eq!(c.messages[0].body, format!("{SECRET} from the phone"));
        assert_eq!(c.messages[0].attachments, ["/a/shot.png"]);
        assert_eq!(c.context.unwrap().path, "/src/app");
        assert!(w.agents_see().is_empty());
        let list = w.drafts_on_phone(T + 3);
        assert_eq!(list.list[0].text, format!("{SECRET} from the phone"));
        assert_ne!(list.list[0].rev, d.rev);
        assert_eq!(
            list.done,
            [Done {
                request: "aaaa0001".into(),
                refused: None
            }]
        );

        // Sent: open for the agents from now on, and to the phone too.
        w.phone_draft("draft-send", "aaaa0002", "t1", &list.list[0].rev, T + 4);
        let r = w.sync(T + 4);
        assert_eq!(r.applied, ["sent t1"]);
        assert_eq!(r.sent, ["conversation:t1", "drafts"]);
        assert_eq!(w.agents_see(), ["t1"]);
        let got = w.phone_receives(T + 5);
        let t1 = &find(&got, "conversation:t1")["conversation"];
        assert_eq!(t1["status"], "open");
        let drafts = &find(&got, "drafts")["drafts"];
        assert_eq!(drafts["list"], serde_json::json!([]));
        assert_eq!(drafts["done"][1]["request"], "aaaa0002");

        // A new draft, then another sent at once.
        w.phone_sends(
            &format!(r#"{{"v":1,"type":"draft-save","body":"{SECRET}","request":"aaaa0003","kind":"task","send":false}}"#),
            T + 6,
        );
        w.phone_sends(
            r#"{"v":1,"type":"draft-save","body":"Why?","request":"aaaa0004","kind":"question","send":true}"#,
            T + 7,
        );
        let r = w.sync(T + 8);
        assert_eq!(r.applied, ["saved a new draft", "started t3"]);
        assert_eq!(w.draft_ids(), ["t2"]);
        assert_eq!(w.agents_see(), ["t1", "t3"]);
        assert!(!format!("{r:?}").contains(SECRET), "{r:?}");
        let list = w.drafts_on_phone(T + 9);
        assert_eq!((list.list.len(), list.list[0].id.as_str()), (1, "t2"));

        // Deleted.
        w.phone_draft("draft-delete", "aaaa0005", "t2", &list.list[0].rev, T + 10);
        assert_eq!(w.sync(T + 10).applied, ["deleted a draft"]);
        assert!(!w.local.conversations.join("t2.json").exists());
        assert!(w.drafts_on_phone(T + 11).list.is_empty());
        assert!(w.sync(T + 12).sent.is_empty());
    }

    /// What the phone did to a version of a draft that is not the desktop's
    /// any more is not done, and the phone learns why.
    #[test]
    fn an_outdated_copy_of_a_draft_changes_nothing() {
        let w = World::with_draft("outdated");
        let path = w.local.conversations.join("t1.json");
        let old = w.drafts_on_phone(T + 1).list[0].rev.clone();

        conversation::update_draft(&path, &old, |c| {
            c.edit(ConvKind::Task, "Leave the parser alone");
            Ok(())
        })
        .unwrap();
        let before = fs::read(&path).unwrap();
        w.phone_draft("draft-save", "bbbb0001", "t1", &old, T + 2);
        w.phone_draft("draft-send", "bbbb0002", "t1", &old, T + 3);
        w.phone_draft("draft-delete", "bbbb0003", "t1", &old, T + 4);
        let r = w.sync(T + 5);
        assert_eq!(r.error, None);
        assert!(r.applied.is_empty(), "{r:?}");
        assert_eq!(
            r.refused,
            [
                "the change to a draft was not saved, because the draft was changed meanwhile",
                "a draft was not sent, because the draft was changed meanwhile",
                "a draft was not deleted, because the draft was changed meanwhile",
            ]
        );
        assert!(!format!("{r:?}").contains(SECRET), "{r:?}");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(w.agents_see().is_empty());
        assert_eq!(r.sent, ["note", "note", "note", "drafts"]);
        let got = w.phone_receives(T + 6);
        let notes: Vec<&str> = got.iter().filter_map(|m| m["body"].as_str()).collect();
        assert!(
            notes.contains(
                &"Not done on the desktop: a draft was not sent, because the draft was \
                  changed meanwhile."
            ),
            "{notes:?}"
        );
        let drafts = &find(&got, "drafts")["drafts"];
        assert_eq!(drafts["list"][0]["text"], "Leave the parser alone");
        assert_eq!(drafts["done"][0]["request"], "bbbb0001");
        let refused = drafts["done"][0]["refused"].as_str().unwrap();
        assert_eq!(
            refused,
            "the change to a draft was not saved, because the draft was changed meanwhile."
        );

        // Sent on the desktop meanwhile; then one that was deleted there.
        let rev = w.conversation("t1").rev();
        conversation::activate(&path, &rev).unwrap();
        w.phone_draft("draft-save", "bbbb0004", "t1", &rev, T + 7);
        w.phone_draft("draft-delete", "bbbb0005", "t1", &rev, T + 8);
        w.phone_draft("draft-send", "bbbb0006", "t9", &rev, T + 9);
        w.phone_draft("draft-send", "bbbb0007", "../t1", &rev, T + 10);
        let r = w.sync(T + 11);
        assert_eq!(
            r.refused,
            [
                "the change to a draft was not saved, because the draft was sent meanwhile",
                "a draft was not deleted, because the draft was sent meanwhile",
                "a draft was not sent, because the draft was deleted meanwhile",
                "a draft was not sent, because there is no such draft",
            ]
        );
        let c = w.conversation("t1");
        assert_eq!(c.status, ConvStatus::Open);
        assert_eq!(c.messages[0].body, "Leave the parser alone");
        // The phone's copy of it is gone from the list.
        assert!(w.drafts_on_phone(T + 12).list.is_empty());

        // Deleting what is deleted already is as the user wants it.
        w.phone_draft("draft-delete", "bbbb0008", "t9", &rev, T + 13);
        assert_eq!(w.sync(T + 13).applied, ["deleted a draft"]);
    }

    #[test]
    fn a_repeated_request_is_carried_out_once() {
        let w = World::with_draft("repeated");
        let new = format!(
            r#"{{"v":1,"type":"draft-save","body":"{SECRET} too","request":"cccc0001","kind":"task","send":false}}"#
        );
        // The phone sent it twice, as it does when the first try seemed to
        // fail.
        w.phone_sends(&new, T + 1);
        w.phone_sends(&new, T + 2);
        assert_eq!(w.sync(T + 3).applied, ["saved a new draft"]);
        assert_eq!(w.draft_ids(), ["t1", "t2"]);
        assert_eq!(w.drafts_on_phone(T + 4).done.len(), 1);

        // Again: nothing is done, but the phone gets the answer again.
        w.phone_sends(&new, T + 5);
        let r = w.sync(T + 5);
        assert!(r.applied.is_empty() && r.refused.is_empty(), "{r:?}");
        assert_eq!(r.sent, ["drafts"]);
        assert_eq!(w.drafts_on_phone(T + 6).done[0].request, "cccc0001");
        assert_eq!(w.draft_ids(), ["t1", "t2"]);

        // Not even when the draft was deleted since.
        let path = w.local.conversations.join("t2.json");
        conversation::delete_draft(&path, &w.conversation("t2").rev()).unwrap();
        w.phone_sends(&new, T + 7);
        w.sync(T + 7);
        assert_eq!(w.draft_ids(), ["t1"]);

        // A sync that ended after carrying requests out, before it could
        // note that: the messages are taken again.
        let rev = w.conversation("t1").rev();
        let state = w.local.file("sync", &short_id(w.phone.public()), "json");
        let before = fs::read(&state).unwrap();
        w.phone_sends(&new.replace("cccc0001", "cccc0002"), T + 8);
        w.phone_draft("draft-save", "cccc0003", "t1", &rev, T + 9);
        assert_eq!(w.sync(T + 10).applied.len(), 2);
        assert_eq!(w.draft_ids(), ["t1", "t2"]);
        fs::write(&state, before).unwrap();
        w.phone_sends(&new.replace("cccc0001", "cccc0002"), T + 11);
        w.phone_draft("draft-save", "cccc0003", "t1", &rev, T + 12);
        let r = w.sync(T + 13);
        assert_eq!(r.applied, ["a repeated request, done before"; 2]);
        assert!(r.refused.is_empty());
        assert_eq!(w.draft_ids(), ["t1", "t2"]);
        assert_eq!(w.drafts_on_phone(T + 14).done.len(), 3);
    }

    #[test]
    fn the_desktops_own_changes_to_drafts_reach_the_phone() {
        let w = World::with_draft("desktop-changes");
        w.phone_receives(T + 1);
        let path = w.local.conversations.join("t1.json");
        conversation::update_draft(&path, &w.conversation("t1").rev(), |c| {
            c.edit(ConvKind::Task, "Another text");
            Ok(())
        })
        .unwrap();
        assert_eq!(w.sync(T + 2).sent, ["drafts"]);
        assert_eq!(w.drafts_on_phone(T + 3).list[0].text, "Another text");
        conversation::delete_draft(&path, &w.conversation("t1").rev()).unwrap();
        assert_eq!(w.sync(T + 4).sent, ["drafts"]);
        assert!(w.drafts_on_phone(T + 5).list.is_empty());

        // An unreadable request is answered too, and is no note for the
        // agents.
        w.phone_sends(
            &format!(r#"{{"v":1,"type":"draft-save","body":["{SECRET}"],"request":"dddd0001"}}"#),
            T + 6,
        );
        w.phone_sends(
            &format!(
                r#"{{"v":2,"type":"draft-pin","body":"{SECRET}","request":"dddd0002","rev":"0"}}"#
            ),
            T + 7,
        );
        let r = w.sync(T + 8);
        assert_eq!((r.applied.len(), r.refused.len()), (0, 2), "{r:?}");
        assert!(!format!("{r:?}").contains(SECRET), "{r:?}");
        assert!(w.agents_see().is_empty() && w.draft_ids().is_empty());
        let done = w.drafts_on_phone(T + 9).done;
        assert!(done.len() == 2 && done.iter().all(|d| d.refused.is_some()));
    }

    #[test]
    fn the_desktops_key_is_published_when_it_rotates() {
        let w = World::new("rotate");
        w.phone_mailbox().publish_cert().unwrap();
        let first = w.sync(T);
        assert!(first.published_key);
        let cert = |now| w.phone_mailbox().peer_key(now).unwrap().0;
        let k1 = cert(T);
        assert!(!w.sync(T + 3600).published_key);

        // A day later it is published again, unchanged.
        assert!(w.sync(T + REPUBLISH_AFTER).published_key);
        assert_eq!(cert(T + REPUBLISH_AFTER), k1);

        // After a week the key rotates; the phone sees the new one, and
        // messages it sealed to the old one still open.
        let later = T + sealed::ROTATE_AFTER;
        w.add_question("q1", Status::Pending);
        w.phone_sends(
            r#"{"v":1,"type":"text","body":"sealed to the old key"}"#,
            later - 10,
        );
        let r = w.sync(later);
        assert!(r.published_key);
        assert_eq!(r.applied, vec!["note: started t1"]);
        let k2 = cert(later);
        assert_ne!(k2.key_id(), k1.key_id());
        assert_eq!(&k2, w.desktop_keys(later).current());
        // The phone can seal to it.
        w.phone_sends(
            r#"{"v":1,"type":"dismiss","conversation_id":"t1"}"#,
            later + 1,
        );
        assert_eq!(w.sync(later + 2).applied, vec!["dismissed t1"]);
    }

    #[test]
    fn a_new_version_waits_for_the_next_second() {
        let w = World::new("second");
        w.phone_mailbox().publish_cert().unwrap();
        w.add_question("q1", Status::Pending);
        assert_eq!(w.sync(T).sent, vec!["question:q1"]);
        question::update(&w.local.questions.join("q1.json"), |q| {
            q.title = "Changed".into();
            Ok(())
        })
        .unwrap();
        let r = w.sync(T);
        assert!(r.sent.is_empty());
        assert_eq!(r.deferred, vec!["question:q1"]);
        assert_eq!(w.sync(T + 1).sent, vec!["question:q1"]);
        let got = w.phone_receives(T + 2);
        assert_eq!(got.len(), 2);
        assert_eq!(got[1]["question"]["title"], "Changed");
    }

    #[test]
    fn one_sync_at_a_time() {
        let w = World::new("lock");
        w.phone_mailbox().publish_cert().unwrap();
        w.add_question("q1", Status::Pending);
        let id = short_id(w.phone.public());
        fs::create_dir_all(&w.local.state).unwrap();
        let held = TryLock::new(&w.local.file("sync", &id, "lock"))
            .unwrap()
            .unwrap();
        let r = w.sync(T);
        assert_eq!(r.error.as_deref(), Some("another phone sync is running"));
        assert!(r.sent.is_empty());
        drop(held);
        assert_eq!(w.sync(T + 1).sent, vec!["question:q1"]);
    }

    /// The desktop's steps of a live run with the phone app's own code,
    /// through a folder both use as the bucket (the phone's DirBlobStore):
    ///
    /// ```text
    /// GHV_INTEROP_STEP=<step> GHV_INTEROP_STORE=<folder> GHV_INTEROP_WORK=<folder> \
    ///     cargo test --lib phone_sync::tests::interop_step -- --ignored --nocapture
    /// ```
    /// Steps: `desktop-offer` (the pairing code in `<work>/offer.uri`, as the
    /// phone's InteropStepTest reads it), `desktop-accept` (trust the phone
    /// that answered), `desktop-ask` (a pending question q1 and an open task
    /// t1), `desktop-repos` (saves [`sample_snapshot`] as the repository
    /// status, made now), `desktop-draft` (a draft with a file and a pull
    /// request), `desktop-sync` (one pass; fails on errors or rejected
    /// objects), `desktop-show` (the questions, conversations and drafts).
    #[test]
    #[ignore]
    fn interop_step() {
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("set {n}"));
        let (step, store, work) = (
            var("GHV_INTEROP_STEP"),
            PathBuf::from(var("GHV_INTEROP_STORE")),
            PathBuf::from(var("GHV_INTEROP_WORK")),
        );
        let local = Local {
            questions: work.join("desktop/questions"),
            conversations: work.join("desktop/conversations"),
            state: work.join("desktop/instance"),
        };
        let me = InstanceKey::load_or_create_in(&local.state).unwrap();
        let peers_path = local.state.join("peers.json");
        let bucket = DirStore::new(&store);
        match step.as_str() {
            "desktop-offer" => {
                let config = S3Config {
                    endpoint: "https://s3.eu-north-1.amazonaws.com".into(),
                    region: "eu-north-1".into(),
                    bucket: "my-bucket".into(),
                    path_style: false,
                    access_key: "unused".into(),
                    secret_key: "unused".into(),
                };
                let offer = pairing::PairingOffer::new(&config, &me, None).unwrap();
                pairing::publish_offer(&bucket, &offer, &me).unwrap();
                fs::write(work.join("offer.uri"), offer.to_uri()).unwrap();
                println!("desktop {}", me.public().fingerprint());
            }
            "desktop-accept" => {
                let uri = fs::read_to_string(work.join("offer.uri")).unwrap();
                let offer = pairing::PairingOffer::from_uri(uri.trim()).unwrap();
                let found = pairing::find_requests(&bucket, &offer).unwrap();
                assert_eq!(found.len(), 1, "pairing requests");
                let peer =
                    pairing::accept(&bucket, &offer, &found[0], "Phone", &peers_path).unwrap();
                println!("accepted phone {}", peer.fingerprint);
            }
            "desktop-ask" => {
                let mut q = Question {
                    id: "q1".into(),
                    title: "Test question: can you answer this from the app?".into(),
                    body: "Pick one.".into(),
                    asked_by: "claude".into(),
                    options: ["Yes, it works", "It showed up, but something was off"]
                        .iter()
                        .map(|l| Choice {
                            label: l.to_string(),
                            ..Choice::default()
                        })
                        .collect(),
                    task: Some("t1".into()),
                    created_at: crate::agent::now_utc(),
                    ..Question::default()
                };
                question::save(&local.questions.join("q1.json"), &mut q).unwrap();
                let mut c = Conversation {
                    id: "t1".into(),
                    title: "Build the phone sync".into(),
                    kind: ConvKind::Task,
                    created_at: crate::agent::now_utc(),
                    ..Conversation::default()
                };
                c.add_with_files("Please build it", &["/home/u/shot.png".to_string()]);
                c.add(Author::Agent, "claude", "Working on it.");
                conversation::save(&local.conversations.join("t1.json"), &mut c).unwrap();
                println!("asked q1, opened t1");
            }
            "desktop-repos" => {
                let snapshot = Snapshot {
                    at: sealed::now(),
                    ..sample_snapshot()
                };
                repo_status::save(&repo_status::path_in(&local.state), &snapshot).unwrap();
                println!(
                    "saved the repository status of {} repos",
                    snapshot.repos.len()
                );
            }
            "desktop-draft" => {
                let context = crate::question::QuestionContext {
                    host: "github.com".into(),
                    owner: "o".into(),
                    name: "app".into(),
                    path: "/home/u/src/app".into(),
                    pr: Some(7),
                    ..Default::default()
                };
                let mut c = Conversation::compose(
                    ConvKind::Task,
                    "",
                    "",
                    Some(context),
                    "Look at the flaky test ✓",
                    &["/home/u/shot.png".into()],
                )
                .unwrap();
                c.status = ConvStatus::Draft;
                let id = conversation::add_new(&local.conversations, c).unwrap();
                println!("saved the draft {id}");
            }
            "desktop-sync" => {
                let now = sealed::now();
                let keys =
                    ReceivingKeys::load_or_rotate_in(&local.state.join("kem"), &me, now).unwrap();
                let peers = pairing::load_peers(&peers_path).unwrap();
                let r = sync_peer(&bucket, &peers[0], &me, &keys, &local, now);
                println!("{}", serde_json::to_string(&r).unwrap());
                assert!(r.error.is_none() && r.rejected.is_empty(), "{r:?}");
            }
            "desktop-show" => {
                for (_, q) in question::list_in(&local.questions) {
                    let a = q.answer.map(|a| (a.choices, a.text));
                    println!("{} {} {a:?}", q.id, q.status.name());
                }
                for (_, c) in conversation::list_in(&local.conversations) {
                    let last = c.last().map(|m| (m.from, m.body.clone()));
                    let n = c.messages.len();
                    println!(
                        "{} {:?} {:?} {n} messages, last {last:?}",
                        c.id, c.kind, c.status
                    );
                }
                for (_, c) in conversation::drafts_in(&local.conversations) {
                    let m = c.last().unwrap();
                    println!(
                        "draft {} {:?} {:?} {:?} {:?} about {:?}",
                        c.id,
                        c.kind,
                        c.title,
                        m.body,
                        m.attachments,
                        c.context.as_ref().map(|x| (&x.path, x.pr))
                    );
                }
            }
            other => panic!("unknown step {other}"),
        }
    }

    #[test]
    fn a_failing_action_stays_in_the_bucket() {
        let w = World::new("retry");
        w.phone_mailbox().publish_cert().unwrap();
        w.add_question("q1", Status::Pending);
        assert!(w.sync(T).error.is_none());
        // The question is locked by someone else for longer than an
        // update waits: the answer is not lost, it is applied next time.
        let lock = w.local.questions.join("q1.lock");
        fs::write(&lock, "").unwrap();
        w.phone_sends(r#"{"v":1,"type":"answer","question_id":"q1","status":"answered","choices":["Keep"],"text":""}"#, T + 1);
        w.phone_sends(r#"{"v":1,"type":"text","body":"before the lock"}"#, T);
        let r = w.sync(T + 2);
        assert!(r.error.as_deref().unwrap().contains("locked"), "{r:?}");
        assert_eq!(w.question("q1").status, Status::Pending);
        // What was applied before the failure still reached the phone.
        assert_eq!(r.applied, vec!["note: started t1"]);
        assert_eq!(r.sent, vec!["conversation:t1"]);
        fs::remove_file(&lock).unwrap();
        let r = w.sync(T + 3);
        assert_eq!(r.applied, vec!["q1 answered: Keep"]);
        assert_eq!(w.question("q1").status, Status::Answered);
    }
}
