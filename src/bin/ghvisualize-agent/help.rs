// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

//! Help texts. Written for agents that learn the tool from `--help` alone,
//! so each command's page is complete on its own.

pub const OVERVIEW: &str = "\
ghvisualize-agent: prepare a pull request review for a human reviewer

The tool records review notes, staged line comments and an overall verdict
in a local draft for one pull request. It never posts anything to GitHub.
Each draft with a verdict or staged comments becomes a review task in the
ghvisualize app's main window; the reviewer opens it there (the pull
request's diff window shows the draft live), edits it and decides what to
post.

Usage:
  ghvisualize-agent inbox [--wait] / take <ID> / read <ID>
  ghvisualize-agent reply <ID> --body TEXT / done <ID> [--body TEXT]
  ghvisualize-agent ask --body TEXT [--option LABEL]... [options]
  ghvisualize-agent answer <ID> [--wait]
  ghvisualize-agent repos [options]
  ghvisualize-agent [-C DIR|-R REPO] prs [options]
  ghvisualize-agent [-C DIR|-R REPO] <command> <PR> [arguments] [options]
  ghvisualize-agent help [<command> | all]
  ghvisualize-agent <command> --help

Working for the user (questions and tasks the user gives agents in the
ghvisualize window):
  inbox     List questions and tasks that wait for an agent; --wait blocks
            until there is one.
  take      Claim one, so no other agent works on it. Safe when several
            agents race: exactly one wins.
  read      Print a conversation (and show the user you have read it).
  reply     Answer a question (or tell the user something about a task).
  done      Report a task as done, or with --failed as not done.
  release   Give a taken question or task back to the other agents.
  agents    List the agents serving the inbox (active: polled in the last
            20 minutes) and what each has taken.

Asking the user (when no chat prompt is available):
  ask       Ask the user a question in the ghvisualize window: options to
            choose from and/or a written answer, optionally about a
            repository, pull request, files and lines. --wait blocks until
            the user answers.
  answer    Print a question's answer, or wait for it.
  questions List open questions (--all: answered ones too).
  withdraw  Take back a question that is no longer needed.

Finding work:
  repos     List the repositories ghvisualize monitors (with their local
            clones) and their open pull request counts, including how many
            request your review.
  prs       List a repository's open pull requests: author, state, CI,
            stacking, whether your review is requested, whether a draft
            review exists.

Reviewing one pull request:
  show      Print the pull request, its open review threads, the current
            draft and the diff with old/new line numbers. Start here.
  note      Add a note for the reviewer (never posted): about the change in
            general, a file, or specific lines.
  comment   Stage a comment on lines of the diff, for the reviewer to post.
  verdict   Set the overall recommendation: approve, approve-with-comment or
            request-changes (with text).
  list      Print the draft (add --json for machine-readable output).
  remove    Remove items from the draft by id, or the verdict.
  clear     Delete the whole draft.

This installation:
  instance-key  Print this ghvisualize's public instance key and
            fingerprint (created on first use), for other apps to pin.
  phone-sync  Sync with the paired phones now: send them the open
            questions and conversations and the repository status, apply
            their answers and replies.
            The ghvisualize app does this every 20 seconds while it runs.
  statusline  Claude Code's status line command: prints a short status
            line and keeps the plan's usage limits (5-hour, weekly) for the
            ghvisualize window's menu bar.

<PR> is the pull request number (\"123\" or \"#123\").

Global options:
  -C, --repo DIR   A local clone of the repository (default: the current
                   directory). The GitHub host, owner and name come from its
                   git remote (origin, or else the first remote).
  -R, --repo-name REPO
                   A repository ghvisualize monitors, as OWNER/NAME (or
                   HOST/OWNER/NAME), instead of -C. `repos` lists them.
  -h, --help       Help for the tool, or for a command after its name.
  -V, --version    Print the version.

Notes, comments and the verdict:
  - A note is advice for the reviewer: what deserves attention, risks,
    context, questions to consider. It is not posted.
  - A comment is written as if the reviewer posted it to the pull request's
    author. It must be on lines the diff shows (GitHub refuses comments
    elsewhere); the tool checks this and fails with an explanation if not.
  - The verdict sums up the review. approve-with-comment and request-changes
    need the review text that would be posted with it.

Suggested workflow:
  1. ghvisualize-agent repos                which repositories, how busy
  2. ghvisualize-agent -R O/N prs --review-requested
                                            pull requests waiting for you
  3. ghvisualize-agent -R O/N show <PR>     read the change and line numbers
  4. note / comment for each finding        one finding per item
  5. ghvisualize-agent -R O/N verdict <PR> ...
                                            the overall recommendation
  6. ghvisualize-agent -R O/N list <PR>     check the result

Freshness:
  repos and prs cache what they fetch from GitHub and fetch again when it is
  older than 10 minutes; --refresh fetches now, --max-age SECONDS sets the
  limit. show, note, comment and verdict always use the current state of
  the pull request.

Output and exit status:
  Commands print a short confirmation (with the new item's id) on standard
  output. Warnings go to standard error. On failure the exit status is 1 and
  standard error says what was wrong; nothing is written then.

Run `ghvisualize-agent help <command>` for a command's details, or
`ghvisualize-agent help all` for everything at once.
";

pub const INBOX: &str = "\
ghvisualize-agent inbox: questions and tasks from the user

Usage:
  ghvisualize-agent inbox [--from NAME] [--wait [--timeout SECONDS]]
                          [--all] [--json]

The user gives agents work from the ghvisualize window (Agent → Ask an
agent…): a question, which expects a reply, or a task, which expects the
work done and a report when it is. Each is a conversation with an id (t1,
t2, ...). inbox lists the open ones whose last message is the user's,
oldest first (by when the user sent them, which need not be the order of
the ids):
  <ID> question|task [waiting for an agent] <title>
      started <when> [for <agent name>][; taken by <agent> <when>]
      about <repo> (clone <path>) [#PR] [files and lines]
      --- user, <when>:
      <the user's latest message>

Several agents may serve the same user. With --from, inbox leaves out what
other agents have taken. To work on one:
  1. ghvisualize-agent take <ID> --from NAME    exit 5: another agent won
  2. ghvisualize-agent read <ID>                the whole conversation
  3. ghvisualize-agent reply <ID> --from NAME --body ...    (questions)
     ghvisualize-agent done <ID> --from NAME [--body ...]   (tasks)
The user may then follow up; the conversation stays yours and shows up in
your inbox again.

The user can also write drafts, to send later. A draft is private: inbox
never lists it, not even with --all, and read, take, release, reply, done
and ask --task refuse its id. Once the user sends it, it is a new question
or task like any other (inbox --wait returns it), started at that moment.

Options:
  --from NAME         Your name: list conversations addressed to you and
                      those for any agent (the user may address one agent).
                      Polling with a name also records you as an active
                      agent, shown in the ghvisualize window for 20 minutes
                      after your last poll (refreshed while --wait blocks).
  --wait              Block until at least one conversation waits.
  --timeout SECONDS   Stop waiting after this long.
  --all               List every conversation, also those waiting for the
                      user and dismissed ones (but never the user's drafts).
  --json              Print a JSON array of conversations (see `read`).

Exit status: 0 when something was listed, 2 when nothing was (also when
--timeout ran out), 1 on errors. An agent serving the user can loop:
  while true; do
    ghvisualize-agent inbox --from me --wait --timeout 500 && break
  done
then take the first item; if take exits 5, look at inbox again.

Example:
  ghvisualize-agent inbox --from release-bot --wait --timeout 500
";

pub const READ: &str = "\
ghvisualize-agent read: print a conversation

Usage:
  ghvisualize-agent read <ID> [--json]

Prints every message of a conversation, oldest first, in the format of
`inbox`, then any questions agents asked the user about it (`ask --task`)
as \"question <ID> (<status>: <answer>): <title>\"; an agent's report on a task is shown as \"<agent> reports DONE\" or
\"reports NOT DONE\". Files the user attached to a message follow it, one
per line, as \"attached: <full path>\"; they are on this machine (a
screenshot, a log, ...): read them from there. Reading marks the user's messages as seen, which the
user sees in the ghvisualize window. Take the conversation first (`take`)
when other agents may be working too.

--json prints:
  {\"id\", \"title\", \"to\", \"kind\": \"question\"|\"task\",
   \"taken_by\": {\"name\", \"at\"}, \"status\": \"open\"|\"dismissed\",
   \"context\": {\"host\", \"owner\", \"name\", \"path\", \"pr\",
               \"refs\": [{\"path\", \"start_line\", \"line\"}]},
   \"messages\": [{\"from\": \"user\"|\"agent\", \"name\", \"body\", \"at\",
                 \"seen_at\", \"report\": \"done\"|\"failed\",
                 \"attachments\": [\"<full path>\", ...]}],
   \"created_at\"}
  (absent parts are left out).

Example:
  ghvisualize-agent read t3
";

pub const REPLY: &str = "\
ghvisualize-agent reply: answer in a conversation

Usage:
  ghvisualize-agent reply <ID> --body TEXT [--from NAME]

Adds your message to the conversation. It becomes a task in the user's
ghvisualize window; the user asks further (the conversation then waits for
an agent again, see `inbox`) or dismisses it. You may reply more than once.
For tasks, report the outcome with `done` instead; `reply` there is for
questions back to the user or progress notes.

With --from, replying takes the conversation if nobody has; if another
agent has taken it, nothing is written and the exit status is 5. Without
--from, only conversations nobody has taken accept replies. Dismissed
conversations take no replies.

Options:
  --body TEXT         The reply (Markdown). \"-\" reads it from standard
                      input; --body-file FILE reads a file.
  --from NAME         Your name, shown to the user.

Example:
  ghvisualize-agent reply t3 --from release-bot --body-file answer.md
";

pub const INSTANCE_KEY: &str = "\
ghvisualize-agent instance-key: this installation's identity

Usage:
  ghvisualize-agent instance-key [--json]

Every ghvisualize installation (one per user and machine) has an instance
key, like an SSH host key: created on first use, then kept. Other apps (and
later perhaps a phone) pin its fingerprint on first contact and check later
that they talk to the same instance. The key only signs; connections will
get their own encryption keys, so a stolen instance key cannot decrypt past
traffic.

The key is a hybrid of Ed25519 and ML-DSA-65 (FIPS 204, post-quantum); a
signature is valid only if both halves verify.

Files, in ghvisualize's data directory (GHVISUALIZE_INSTANCE_DIR overrides
it):
  instance/instance_key       the private key (mode 0600; refused if others
                              can read it). Never print or copy it.
  instance/instance_key.pub   the public key line printed below.

Prints:
  fingerprint: SHA256:<base64>
  public key:  ghvisualize-ed25519-mldsa65 <base64 key blob> <comment>
  file:        <path of instance_key.pub>

Options:
  --json    Print {\"algorithm\", \"fingerprint\", \"public_key\" (the whole
            line), \"public_key_file\"}.

The ghvisualize window shows the fingerprint under Help → About.

Example:
  ghvisualize-agent instance-key --json
";

pub const PHONE_SYNC: &str = "\
ghvisualize-agent phone-sync: sync with the paired phones now

Usage:
  ghvisualize-agent phone-sync [--json]

Phones are paired in the ghvisualize app (Settings → Phone pairing…),
through an S3-compatible bucket. Everything in the bucket is encrypted to
the phone and signed by this installation. One sync, for each paired phone:

  1. Publishes this installation's receiving key when it has rotated (weekly),
     and daily anyway, so the phone can always encrypt to a current key.
  2. Takes the phone's messages and applies them, as the app's dialogs would:
     an answer to a question (or declining it), a reply in a conversation,
     dismissing a conversation, a note, which becomes a new question for
     the agents (a conversation, as if asked with Agent → Ask an agent…), or
     what the user did with their own drafts.
     What cannot be applied (the question was answered meanwhile, the
     answer does not fit its options) is sent back to the phone as a note
     saying why.
  3. Sends every pending question and open conversation that changed since
     it was last sent, and the final state of those the phone has that are
     no longer open (answered, declined, withdrawn, dismissed). The user's
     drafts go to their phones too, but stay private: nothing printed here
     quotes one, and the inbox has it only once the user sends it.
  4. Sends the repository status (open pull requests with CI, reviews and
     conflicts, the default branch's recent commits, the local clones) when
     it changed, and at most hourly when only its time did. It is the one
     the app saved after its last refresh (instance/repo-status.json): this
     command does not ask GitHub itself.

The ghvisualize app does the same every 20 seconds while it runs, so this
command is for when the app is not running, or to sync at once. Two syncs
never run at the same time: one that finds another running skips that
phone and says so.

Prints one line per phone: what it applied and sent, or why it failed.
Says so when no phone is paired.

Options:
  --json    Print a list with, for each phone: name, fingerprint,
            published_key (true/false), applied, refused, rejected (objects
            that did not verify; deleted), sent (\"question:q3\",
            \"conversation:t2\", \"repos\", \"drafts\" or \"note\"), deferred
            (changed again within the same second; sent next time) and error
            (absent when it worked).

Exit status: 0 when every phone synced, 1 when one failed.

Files, in ghvisualize's data directory (GHVISUALIZE_INSTANCE_DIR overrides
it): instance/peers.json (the paired phones), instance/s3.json (the
bucket; never print it, it holds the secret key), instance/sync-<id>.json
(what was sent to each phone), instance/seen-<id>.json (the ids of its
messages already taken, against replays) and instance/repo-status.json
(the repository status the app saved).

Example:
  ghvisualize-agent phone-sync
";

pub const STATUSLINE: &str = "\
ghvisualize-agent statusline: Claude Code plan usage for the ghvisualize window

Usage:
  ghvisualize-agent statusline < STATUS-JSON

Set it as Claude Code's status line, in ~/.claude/settings.json (inside the
top-level object):
  \"statusLine\": {
    \"type\": \"command\",
    \"command\": \"ghvisualize-agent statusline\"
  }

Claude Code runs its status line command with JSON about the session on
standard input and shows what the command prints. For claude.ai Pro, Max
and Ultra subscribers, after the session's first response, the JSON holds
the plan's limits: rate_limits.five_hour and rate_limits.seven_day, each with
used_percentage (0-100) and resets_at (Unix seconds); behind a Claude apps
gateway also rate_limits.spend_limit. This command:

  1. Prints a short status line: the model, the context used and the
     limits, e.g. \"Opus · ctx 25% · 5h 42% · 7d 18%\".
  2. Keeps the limits in a small file, which the ghvisualize app shows in its
     menu bar: 5-hour and weekly bars with the time to their reset. Nothing
     else of the input is stored (no prompt, transcript, path or model); the
     session id only as a short hash.

Without rate_limits in the input (no subscription, or before the first
response) the file is left as it is. Several sessions may run the command;
each passes the limits as of its own last response, so a session's report
counts only when it changed since that session's last one, and a session
heard from for the first time can only raise a window's usage or start a
later window.

It never makes Claude Code wait: when another run holds the file's lock it
skips writing. Problems go to standard error (claude --debug logs them);
the exit status is 0 whatever the input. Run from a terminal, without
input, it fails with a hint.

The file: $XDG_RUNTIME_DIR/ghvisualize/claude-limits.json when that
directory exists, else claude-limits.json in ghvisualize's data directory
(~/.local/share/ghvisualize on Linux). GHVISUALIZE_CLAUDE_LIMITS_FILE
overrides it (set it for the app as well).

In the Flatpak the command is
  flatpak run --command=ghvisualize-agent org.radiotube.ghvisualize statusline
and in the snap
  ghvisualize.agent statusline
The app's Settings → Claude Code usage… shows the line for this
installation, with a copy button.

Already have a status line script? Pass its input on, e.g. in Bash:
  input=$(cat)
  printf '%s' \"$input\" | ghvisualize-agent statusline >/dev/null

Example (a test that leaves the real file alone):
  echo '{\"model\":{\"display_name\":\"Opus\"},\"rate_limits\":{\"five_hour\":
    {\"used_percentage\":42,\"resets_at\":4102444800}}}' |
    GHVISUALIZE_CLAUDE_LIMITS_FILE=/tmp/limits.json ghvisualize-agent statusline
";

pub const AGENTS: &str = "\
ghvisualize-agent agents: the agents serving the inbox

Usage:
  ghvisualize-agent agents [--all] [--json]

Every `inbox --from NAME` records NAME as an active agent; `take`,
`release`, `reply` and `done` with --from record its last action. An agent
counts as active for 20 minutes after its last poll. The ghvisualize window
shows the same list (\"N active agents\" in the menu bar).

Prints the active agents, most recently polled first:
  <name> [waiting in the inbox|active|inactive] last poll <when>
      last action: <e.g. took t3> <when>
      has <ID> (working on it|waiting for the user): <title>
      runs in <working directory> (pid <pid>)

Options:
  --all     Also list agents that have not polled for 20 minutes.
  --json    Print a JSON array: {\"name\", \"last_poll\", \"waiting\",
            \"active\", \"last_action\", \"last_action_at\", \"cwd\",
            \"pid\", \"taken\": [conversation ids]}.

Example:
  ghvisualize-agent agents --all
";

pub const TAKE: &str = "\
ghvisualize-agent take: claim a question or task

Usage:
  ghvisualize-agent take <ID> --from NAME

Marks the conversation as yours, so other agents leave it alone: their
inbox no longer lists it and their replies are refused. When several
agents take the same conversation at the same moment, exactly one
succeeds (changes to conversation files are made under a lock). The user
sees in the ghvisualize window who is working on it.

Exit status:
  0  taken (or it was already yours)
  5  another agent has taken it: leave it and look at inbox again
  1  errors, including a dismissed conversation or a draft the user has
     not sent

The conversation stays yours when the user follows up. Give it back with
`release`.

Example:
  ghvisualize-agent take t3 --from release-bot
";

pub const RELEASE: &str = "\
ghvisualize-agent release: give a question or task back

Usage:
  ghvisualize-agent release <ID> --from NAME

Removes your claim (see `take`), so another agent can take the
conversation; for example when you cannot finish it. Exit status 5 when it
is another agent's.

Example:
  ghvisualize-agent release t3 --from release-bot
";

pub const DONE: &str = "\
ghvisualize-agent done: report a task as done (or not)

Usage:
  ghvisualize-agent done <ID> --from NAME [--failed] [--body TEXT]

Ends your work on a task: the user sees it as a task in the ghvisualize
window, marked done (or, with --failed, not done), with your text, and can
give further instructions (the task then waits for an agent again) or
dismiss it. Takes the task if nobody has; exit status 5 when another agent
has. Only tasks take reports; answer questions with `reply`.

Options:
  --from NAME         Your name, shown to the user.
  --failed            The task could not be done; say why in --body.
  --body TEXT         What you did, or why it could not be done (Markdown;
                      optional). \"-\" reads it from standard input;
                      --body-file FILE reads a file.

Examples:
  ghvisualize-agent done t4 --from release-bot --body \"Tagged v0.4.0 and published.\"
  ghvisualize-agent done t5 --from release-bot --failed --body \"CI is red on main.\"
";

pub const ASK: &str = "\
ghvisualize-agent ask: ask the user a question

Usage:
  ghvisualize-agent [-C DIR|-R REPO] ask --body TEXT
                    [--option LABEL[::DESCRIPTION]]... [--multiple]
                    [--text none|optional|required] [--title TEXT]
                    [--pr N] [--ref PATH[:LINE[-LINE]]]... [--from NAME]
                    [--note TEXT] [--task ID]
                    [--wait [--timeout SECONDS]] [--json]

Puts a question in front of the user: it appears as a task in the
ghvisualize window (which asks for the user's attention), where the user
picks an option and/or writes an answer, or declines to answer. Use it for
decisions that need a person when there is no other way to ask, for
example when running on your own.

The question:
  --body TEXT         The question in full (Markdown). \"-\" reads it from
                      standard input; --body-file FILE reads a file. Say
                      what you need decided, why, and what you will do with
                      each answer.
  --title TEXT        A short headline for the task list (default: the
                      first line of the body).
  --option LABEL      A choice; repeat for each (two or more). Add a
                      description after \"::\", e.g.
                      --option \"Rebase::keeps the history linear\".
  --multiple          The user may choose several options (default: one).
  --text WHEN         Whether the user writes text: none, optional (the
                      default with options) or required (the default, and
                      the only choice, without options).
  --from NAME         Who is asking (your name or task), shown to the user.
  --note TEXT         A note to yourself, returned with the answer: where
                      you were and what you will do with each answer, so
                      the answer still makes sense if you (or another agent)
                      come back to it with no memory of asking. Shown to the
                      user only folded away.
  --task ID           The conversation (t1, t2, ...) you are working on for
                      the user, when the question comes up in it. The
                      question then shows inside that task in the app, and
                      `read ID` lists it with its answer.

What it is about (all optional; any of them ties the question to a
repository: -C/-R, or the current directory's clone):
  -C DIR / -R REPO    The repository.
  --pr N              A pull request in it.
  --ref PATH[:LINE[-LINE]]
                      A file, a line or a range of lines in the clone (path
                      from the repository's top); repeat for several. The
                      app shows the lines from the user's working tree.

Waiting:
  Without --wait, prints the new question's id (q1, q2, ...) and returns;
  get the answer later with `ghvisualize-agent answer <ID> --wait`.
  --wait              Block until the user answers, then print the answer
                      as `answer` does, with the same exit status.
  --timeout SECONDS   Stop waiting after this long (exit status 2: still
                      pending). The question stays open; wait again with
                      `answer <ID> --wait`. Useful when a single command may
                      only run for a limited time: loop on `answer --wait
                      --timeout 500` until the exit status is not 2.
  --json              Print JSON: {\"id\", \"status\"} without --wait, the
                      whole question (see `answer --help`) with it.

Examples:
  ghvisualize-agent ask --from release-bot --title \"Version for the release?\" \\
      --body \"The changes since 0.3.2 add a new command. Which version?\" \\
      --option \"0.4.0::new feature, minor bump\" --option \"0.3.3::patch only\" --wait
  ghvisualize-agent -R owner/repo ask --pr 42 --ref src/net.rs:80-95 \\
      --body \"Is holding the lock across this await intended?\" --text required
";

pub const ANSWER: &str = "\
ghvisualize-agent answer: get the answer to a question

Usage:
  ghvisualize-agent answer <ID> [--wait [--timeout SECONDS]] [--json]

Prints the question and, once the user has acted, the answer:
  <ID> [<status>] <title>
      asked <when> [by <who>]
      about <repo> [#PR] [references]
      | <question text>
      option: <label>[: <description>]
      your note:       (when you asked with --note)
          <the note>
      chosen: <label>[, <label>...]
      text:            (\"reason:\" when declined)
          <the user's text>
      <status> at <UTC time>

Statuses and exit statuses:
  answered    0  The user chose and/or wrote an answer.
  pending     2  No answer yet (without --wait, or when --timeout ran out).
  declined    3  The user chose not to answer, possibly with a reason:
                 decide yourself, taking the reason into account.
  withdrawn   4  The question was withdrawn.
  An error (no such question, unreadable file) exits with 1.

Options:
  --wait              Wait until the question is no longer pending.
  --timeout SECONDS   Stop waiting after this long (exit status 2).
  --json              Print the question as JSON:
                      {\"id\", \"title\", \"body\", \"asked_by\",
                       \"options\": [{\"label\", \"description\"}],
                       \"multiple\", \"text\": \"none\"|\"optional\"|\"required\",
                       \"context\": {\"host\", \"owner\", \"name\", \"path\",
                                   \"pr\", \"refs\": [{\"path\",
                                   \"start_line\", \"line\"}]},
                       \"note\", \"task\",
                       \"status\", \"answer\": {\"choices\": [labels],
                                               \"text\", \"at\"},
                       \"created_at\"}
                      (absent parts are left out).

Example:
  ghvisualize-agent answer q3 --wait --timeout 500
";

pub const QUESTIONS: &str = "\
ghvisualize-agent questions: list questions

Usage:
  ghvisualize-agent questions [--all] [--json]

Lists the open questions (or, with --all, every question, answered,
declined and withdrawn ones too), oldest first, as
  <ID> [<status>] <title>
      asked <when> [by <who>]
      about <repo> [#PR] [references]
      chosen / text / reason lines once acted on
--json prints an array of questions as `answer --json` prints one.

Example:
  ghvisualize-agent questions --all
";

pub const WITHDRAW: &str = "\
ghvisualize-agent withdraw: take back a question

Usage:
  ghvisualize-agent withdraw <ID>...

Marks open questions as withdrawn, so they leave the user's task list:
for questions that no longer matter (you found the answer, or the work was
cancelled). Fails for questions that are no longer pending.

Example:
  ghvisualize-agent withdraw q3
";

pub const REPOS: &str = "\
ghvisualize-agent repos: list the repositories ghvisualize monitors

Usage:
  ghvisualize-agent repos [--json] [--refresh | --max-age SECONDS]
                          [--no-counts]

Lists the repositories in ghvisualize's configuration: those added to the
app with File → Add repository. Each is a local clone; the GitHub host,
owner and name come from the clone's git remote. Configurations of the
Flatpak and snap packages are read too.

For each repository it prints:
  OWNER/NAME (HOST)  CLONE-PATH
      N open PRs: A by others, B mine, C by bots; D request your review ·
      E open issues · fetched <when>
\"request your review\" counts pull requests that ask the signed-in GitHub
user for a review, directly or through a team.

Options:
  --json              Print a JSON array instead, one object per repository:
                      {\"repo\": \"OWNER/NAME\", \"host\", \"path\", \"config\",
                       \"counts\": {\"open_issues\", \"open_prs\", \"others\",
                                  \"mine\", \"bots\", \"review_requested\",
                                  \"complete\"},
                       \"fetched_at\": \"<UTC time>\", \"error\": \"...\"}
                      (counts and fetched_at are absent with --no-counts or
                      when fetching failed; error says why).
  --refresh           Fetch the counts now instead of using cached ones.
  --max-age SECONDS   Use cached counts up to this old (default 600).
  --no-counts         Only list the repositories; contacts nothing.

Use OWNER/NAME with -R in the other commands.

Examples:
  ghvisualize-agent repos
  ghvisualize-agent repos --refresh --json
";

pub const PRS: &str = "\
ghvisualize-agent prs: list a repository's open pull requests

Usage:
  ghvisualize-agent [-C DIR|-R REPO] prs [--author all|others|mine|bots]
                    [--review-requested] [--no-drafts] [--limit N] [--json]
                    [--refresh | --max-age SECONDS]

Lists the open pull requests, most recently updated first. Each takes two
lines:
  #NUMBER  TITLE
        by AUTHOR (mine|other|bot) · BASE ← HEAD · +ADDED -REMOVED in N files ·
        updated <when> · [tags]
Tags: draft; approved / changes requested / review required; REVIEW
REQUESTED FROM YOU; checks <state>; conflicts; stacked on #N (its base is
that pull request's branch); has agent draft (a ghvisualize-agent draft
exists for it).

Options:
  --author WHO          all (default), others (people other than you), mine,
                        or bots (GitHub Apps such as Dependabot).
  --review-requested    Only pull requests that request your review (directly
                        or through a team).
  --no-drafts           Leave out draft pull requests.
  --limit N             At most N pull requests (after filtering).
  --json                Print JSON instead:
                        {\"repo\", \"host\", \"path\", \"viewer\" (your login),
                         \"fetched_at\", \"prs\": [{\"number\", \"title\", \"url\",
                         \"author\", \"author_kind\", \"draft\",
                         \"review_decision\", \"review_requested_from_you\",
                         \"requested_reviewers\", \"checks\", \"mergeable\",
                         \"head_ref\", \"base_ref\", \"head_commit\",
                         \"stacked_on\", \"labels\", \"additions\", \"deletions\",
                         \"changed_files\", \"created_at\", \"updated_at\",
                         \"has_review_draft\"}]}
  --refresh             Fetch now instead of using the cached list.
  --max-age SECONDS     Use a cached list up to this old (default 600).

Fetching a repository with hundreds of open pull requests takes a while
(progress goes to standard error); the cache makes later calls quick.

Examples:
  ghvisualize-agent -R astral-sh/uv prs --review-requested
  ghvisualize-agent prs --author others --no-drafts --limit 20 --json
";

pub const SHOW: &str = "\
ghvisualize-agent show: print a pull request for review

Usage:
  ghvisualize-agent [-C DIR|-R REPO] show <PR>

Prints, in this order:
  1. The number and title, URL, author, base and head branches, the head
     commit and the size of the change.
  2. The description, under \"--- description ---\".
  3. Unresolved review threads already on GitHub (\"path:line  author: first
     line of the comment\"), so findings are not repeated.
  4. The current draft, if there is one (as `list` prints it).
  5. The diff, under \"--- diff (old and new line numbers) ---\". Each file
     starts with \"### <path> (<status>, +<added> -<removed>)\", each hunk with
     its \"@@ ... @@\" header, and each line is:

         <old number> <new number> <marker> <text>

     The marker is \"+\" (added: new number only), \"-\" (removed: old number
     only) or \" \" (unchanged: both numbers).

Use the numbers for --line and --start-line in `note` and `comment`: the new
number for added and unchanged lines, the old number with --side old for
removed lines.

The diff is fetched from GitHub (or computed in the local clone when GitHub
refuses a very large diff) and cached per head commit.

Example:
  ghvisualize-agent show 123
";

pub const NOTE: &str = "\
ghvisualize-agent note: add a note for the reviewer (never posted)

Usage:
  ghvisualize-agent [-C DIR|-R REPO] note <PR> --body TEXT
  ghvisualize-agent [-C DIR|-R REPO] note <PR> --file PATH --body TEXT
  ghvisualize-agent [-C DIR|-R REPO] note <PR> --file PATH --line N [--start-line N]
                                       [--side new|old] --body TEXT

A note tells the reviewer what deserves attention: a risk, something
unclear, an area to test, context that explains a change. Notes are shown to
the reviewer in the app and are never posted to GitHub. Without --file the
note is about the change in general; with --file only, about that file.

Options:
  --body TEXT         The note (Markdown). \"-\" reads it from standard input.
  --body-file FILE    Read the note from a file instead.
  --file PATH         Path of the file in the pull request (the new path; the
                      old path for a deleted file).
  --line N            The line, or the last line of a range (see `show`).
  --start-line N      The first line of a range.
  --side new|old      new (default): new-file numbers, for added and unchanged
                      lines. old: old-file numbers, for removed lines.

Unlike comments, notes may name lines that are not in the diff or files the
pull request does not change; the tool warns, and the app shows such notes
under the file's header or in a separate section.

Prints \"Added note <id> (<location>).\"; the id (n1, n2, ...) is used by
`remove`.

Examples:
  ghvisualize-agent note 123 --body \"The retry logic moved into Client; worth checking the timeouts.\"
  ghvisualize-agent note 123 --file src/net.rs --line 88 --body \"Holds the lock across an await.\"
  ghvisualize-agent note 123 --file src/net.rs --body - <<'EOF'
  Error handling changed throughout this file:
  - connect() now returns Timeout instead of Io
  EOF
";

pub const COMMENT: &str = "\
ghvisualize-agent comment: stage a comment for the reviewer to post

Usage:
  ghvisualize-agent [-C DIR|-R REPO] comment <PR> --file PATH --line N
                                          [--start-line N] [--side new|old]
                                          --body TEXT

Stages a review comment on one line or a range of lines. The reviewer sees
it in the app, can edit or leave it out, and posts the chosen comments
together with the verdict as one GitHub review. Write the comment as it
should appear on GitHub, addressed to the pull request's author.

Options:
  --file PATH         Path of the file in the pull request (the new path; the
                      old path for a deleted file). Required.
  --line N            The line, or the last line of a range. Required.
  --start-line N      The first line of a range. The range must lie within
                      one hunk of the diff.
  --side new|old      new (default): new-file numbers, for added and unchanged
                      lines. old: old-file numbers, for removed lines.
  --body TEXT         The comment (GitHub Markdown). \"-\" reads it from
                      standard input.
  --body-file FILE    Read the comment from a file instead.

The lines must be in the diff: GitHub only accepts review comments on lines
the diff shows. `show` prints every such line with its numbers. If a line is
not in the diff the command fails and nothing is staged; use `note` for
remarks about code outside the diff or about a whole file.

A GitHub suggestion block proposes replacement code for the commented lines
(new side), which the author can apply with one click:
  ```suggestion
  let timeout = config.timeout.unwrap_or(DEFAULT_TIMEOUT);
  ```

Prints \"Added staged comment <id> (<location>).\"; the id (c1, c2, ...) is
used by `remove`.

Examples:
  ghvisualize-agent comment 123 --file src/net.rs --line 88 --body \"This holds the lock across the await; can it be dropped first?\"
  ghvisualize-agent comment 123 --file src/net.rs --start-line 90 --line 94 --body-file comment.md
  ghvisualize-agent comment 123 --file src/old.rs --line 12 --side old --body \"Why is this check no longer needed?\"
";

pub const VERDICT: &str = "\
ghvisualize-agent verdict: set the overall recommendation

Usage:
  ghvisualize-agent [-C DIR|-R REPO] verdict <PR> approve
  ghvisualize-agent [-C DIR|-R REPO] verdict <PR> approve-with-comment --body TEXT
  ghvisualize-agent [-C DIR|-R REPO] verdict <PR> request-changes --body TEXT

Kinds:
  approve               Approve without a comment. Takes no text.
  approve-with-comment  Approve, with a review text (praise, minor remarks,
                        follow-up ideas). --body is required.
  request-changes       The change should not be merged as is. --body is
                        required: say what must change and why.

The text is the review's main comment, posted to the pull request's author
as written. Put the reasoning meant only for the reviewer in a note instead.
Setting a verdict replaces an earlier one. The reviewer can still choose a
different kind, or a plain comment review, when posting.

Options:
  --body TEXT         The review text (Markdown). \"-\" reads it from standard
                      input.
  --body-file FILE    Read the text from a file instead.

Prints \"Set the verdict: <kind>.\" (or \"Replaced ...\").

Examples:
  ghvisualize-agent verdict 123 approve
  ghvisualize-agent verdict 123 request-changes --body-file review.md
";

pub const LIST: &str = "\
ghvisualize-agent list: print the draft

Usage:
  ghvisualize-agent [-C DIR|-R REPO] list <PR> [--json]

Prints the verdict, the outcome of the last recommendation (if the reviewer
has acted on one), and then each item as
  <id> <note|comment> <location>[ [posted]| [left out]]
followed by its text, indented by four spaces. The location is
\"general\", \"<path>\", \"<path>:<line>\" or \"<path>:<start>-<line>\", with
\" (old)\" for old-side lines. [posted] means the reviewer posted the comment;
[left out] means the reviewer excluded it from the review (or settled the
review without it).

The outcome line, \"outcome: ACTION at TIME, recommended KIND [URL]\", says what
the reviewer did after the last recommendation: APPROVE, COMMENT or
REQUEST_CHANGES when they posted a review from ghvisualize (whatever was
recommended), \"reviewed on GitHub (STATE)\" when they reviewed on GitHub
directly, or \"merged\" / \"closed\". Settling clears the verdict; a new
verdict or comment makes the draft a review task again.

With --json, prints the draft file as JSON (or null when there is none):
  {
    \"version\": 1, \"host\": ..., \"owner\": ..., \"name\": ..., \"number\": 123,
    \"verdict\": {\"kind\": \"approve\" | \"approve-with-comment\" |
                \"request-changes\", \"body\": ..., \"commit\": <head sha>},
    \"items\": [{\"id\": \"c1\", \"kind\": \"note\" | \"comment\",
               \"path\": ..., \"line\": ..., \"start_line\": ...,
               \"side\": \"new\" | \"old\", \"body\": ..., \"commit\": <head sha>,
               \"status\": \"pending\" | \"skipped\" | \"posted\"}, ...],
    \"outcome\": {\"action\": ..., \"recommended\": <verdict kind>,
                \"url\": ..., \"at\": <UTC time>},
    ...
  }
Absent fields (no path, no line, no verdict) are left out.

Example:
  ghvisualize-agent list 123 --json
";

pub const REMOVE: &str = "\
ghvisualize-agent remove: remove items from the draft

Usage:
  ghvisualize-agent [-C DIR|-R REPO] remove <PR> <ID>...

Removes the items with these ids (as printed by `list`, such as n1 or c2);
\"verdict\" removes the verdict. If any id does not exist, nothing is
removed and the command fails. To change an item, remove it and add it
again.

Example:
  ghvisualize-agent remove 123 c2 n4 verdict
";

pub const CLEAR: &str = "\
ghvisualize-agent clear: delete the whole draft

Usage:
  ghvisualize-agent [-C DIR|-R REPO] clear <PR>

Deletes every note, staged comment and the verdict for the pull request,
including what the reviewer has marked as posted or left out. Succeeds when
there is no draft.

Example:
  ghvisualize-agent clear 123
";

pub const FILES: &str = "\
Where drafts are kept:
  ~/.local/share/ghvisualize/reviews/<host>/<owner>/<repo>/<PR>.json on Linux
  (%APPDATA%\\ghvisualize\\data\\reviews on Windows). The environment variable
  GHVISUALIZE_REVIEWS_DIR overrides the directory. The app reads the same
  files, so it shows changes while the agent works.

Agents' heartbeats are kept in ~/.local/share/ghvisualize/agents/
  (GHVISUALIZE_AGENTS_DIR overrides it).

Questions are kept in ~/.local/share/ghvisualize/questions/<ID>.json
  (GHVISUALIZE_QUESTIONS_DIR overrides it), conversations in
  ~/.local/share/ghvisualize/conversations/<ID>.json
  (GHVISUALIZE_CONVERSATIONS_DIR).

Cached GitHub data (for repos and prs) is kept next to the drafts, under
  <host>/<owner>/<repo>/cache/.

Requirements:
  gh (logged in for the repository's host) and git on PATH.
";

/// The help page of a command, if it exists.
pub fn command(name: &str) -> Option<&'static str> {
    Some(match name {
        "inbox" => INBOX,
        "read" => READ,
        "reply" => REPLY,
        "take" => TAKE,
        "agents" => AGENTS,
        "instance-key" => INSTANCE_KEY,
        "phone-sync" => PHONE_SYNC,
        "statusline" => STATUSLINE,
        "release" => RELEASE,
        "done" => DONE,
        "ask" => ASK,
        "answer" => ANSWER,
        "questions" => QUESTIONS,
        "withdraw" => WITHDRAW,
        "repos" => REPOS,
        "prs" => PRS,
        "show" => SHOW,
        "note" => NOTE,
        "comment" => COMMENT,
        "verdict" => VERDICT,
        "list" => LIST,
        "remove" => REMOVE,
        "clear" => CLEAR,
        _ => return None,
    })
}

pub const COMMANDS: [&str; 23] = [
    "inbox",
    "take",
    "read",
    "reply",
    "done",
    "release",
    "agents",
    "instance-key",
    "phone-sync",
    "statusline",
    "ask",
    "answer",
    "questions",
    "withdraw",
    "repos",
    "prs",
    "show",
    "note",
    "comment",
    "verdict",
    "list",
    "remove",
    "clear",
];

/// Every page, for `help all`.
pub fn all() -> String {
    let mut out = String::from(OVERVIEW);
    for name in COMMANDS {
        out.push_str(
            "\n========================================================================\n\n",
        );
        out.push_str(command(name).unwrap_or_default());
    }
    out.push_str("\n========================================================================\n\n");
    out.push_str(FILES);
    out
}
