<img src="assets/logo.svg" width="96" alt="ghvisualize logo">

# ghvisualize

A small egui desktop app that monitors a set of GitHub / GitHub Enterprise
repositories and shows open issues, pull requests and security alerts in one table.

All data comes from the `gh` CLI (`gh api` / `gh api graphql`) and `git`; no tokens
are handled by the app itself. Authenticate with `gh auth login` (add
`--hostname <ghe-host>` for Enterprise servers).

## Adding repositories

The app monitors **local clones**. Use **File → Add repository…** (Ctrl+O) to
pick one or more clone directories, or drag folders onto the window. The
GitHub repo is derived from the clone's `origin` remote (or its first remote)
and re-read on every refresh, so renamed remotes are picked up automatically.
The local path identifies each entry, so two clones of the same repo can be
monitored side by side.

Other menu items: **File → Refresh all** (F5), **File → Quit** (Ctrl+Q), and
**Settings** for the auto-refresh interval and `git fetch` on refresh.

## Columns

| Column        | Source                                                           |
|---------------|------------------------------------------------------------------|
| Issues        | GraphQL open issues (plus the unassigned count)                  |
| Pull requests | GraphQL open PRs by author: other people's, yours, bots'; plus a search for those requesting your review |
| Dependabot    | GraphQL `vulnerabilityAlerts`, by severity                       |
| Code scanning | REST `code-scanning/alerts?state=open`, by severity              |
| Secrets       | REST `secret-scanning/alerts?state=open`                         |
| Local clone   | `git status --porcelain=v2 --branch` (optionally after `git fetch`) |

The pull request column splits the open PRs by who opened them: other
people (in bold), you, and bots (GitHub Apps such as Dependabot and Renovate,
or `[bot]` accounts). An orange "N for you" counts the PRs that request your
review, directly or through a team, and opens them on GitHub. Hover the
total for the draft / approved / changes requested / awaiting review split.

Click a repository's name to browse its local clone: a folder tree of the
working tree's files (tracked, and untracked ones git does not ignore), a
path filter, and the chosen file with line numbers. Right-click a line to
ask an agent about it or give it a task (see Agent reviews below);
right-click the name to open the repository on GitHub instead, or to ask
an agent about the repository or give it a task for it (the Ask an agent
dialog opens with the repository chosen).

Click the pull request count to open a window listing the repo's open pull
requests: title and labels, author, review state and requested reviewers, CI
status, merge conflicts, branch, size and last update, with a filter, an
author choice (everyone, other people, mine, bots) and a "hide drafts"
toggle. Clicking "others", "mine" or "bots" in the overview opens the window
with that author choice. Click a PR's title to see its diff in the program: a file
list (click to jump), collapsible files with old/new line numbers, and added and
removed lines highlighted. Review comment threads appear right below the
line they were made on (unresolved ones open, resolved and outdated ones
folded; click a thread to open or fold it, or a comment's header to open it
on GitHub). Whole-file comments, outdated threads and lines no longer in the
diff are listed under the file's header. Right-click a thread to resolve it
(optionally with a reason, posted as a reply first) or to reopen it;
right-click a comment to hide it (outdated, resolved, duplicate, off-topic,
spam or abuse), show it again, or delete it (your own, after a
confirmation). The **Reviews** list above the diff shows every submitted
review and can dismiss approvals and change requests, with or without a
reason (GitHub requires a message, so an empty reason sends "Dismissed."). GitHub's API refuses diffs that are too large (over
300 files or 20000 lines); those are computed in the local clone instead with
`git diff base...head`, after fetching the PR head (`refs/pull/N/head`) and base
branch from the matching remote if they are missing. That fetch writes no refs
and no `FETCH_HEAD`; it only adds objects. PR numbers link to GitHub.

Stacked pull requests (a PR whose base branch is another open PR's branch, as
made by Graphite, spr, `git town` and the like) are recognised: "Group stacks"
shows each PR indented under the one it builds on, the Stack column says
"on #N" or "base of N" (hover for the whole chain), and "Stacks only" hides
the rest. The diff of a stacked PR can show either this PR alone (against
the PR below it, as on GitHub) or the whole stack against the branch the
bottom PR targets. Big repositories load page by page, with the list
filling in as pages arrive.

The Merge column says what each pull request needs. Ready ones get a
**Merge…** button. When only things that can resolve themselves block it
(reviews, required checks), **Auto-merge…** lets GitHub merge it once they
pass. A branch that is behind a strict base can be **Update**d. Conflicts and
drafts are shown as blockers. The merge dialog offers the methods the
repository allows (merge commit, squash, rebase), lets you edit the commit
title and message, and warns about stacked pull requests. Every action names
the head commit it was decided on, so GitHub refuses it if the pull request
changed in the meantime. You need write access to the repository.

The other counts
open the matching page in the browser. `n/a` means the
section could not be fetched. Hover over it to see why: usually the feature
is not enabled or you lack the access it needs. Security alerts generally
require admin or security-manager access to the repo.

Config (repo list, auto-refresh interval, git-fetch toggle) is stored in
`~/.config/ghvisualize/config.json`.

```sh
cargo run --release
```

## Agent reviews

`ghvisualize-agent` lets an agent (or a script, or a person) prepare a
review of a pull request for you. It never posts anything to GitHub: it
writes a local draft that the pull request's diff window in ghvisualize
shows, live, while the agent works. You decide what gets posted.

```sh
ghvisualize-agent repos                          # monitored repos, PR counts, review requests
ghvisualize-agent -R owner/repo prs --review-requested   # open PRs waiting for you
cd path/to/clone          # or pass -C path/to/clone, or -R owner/repo
ghvisualize-agent show 123                       # PR, open threads, numbered diff
ghvisualize-agent note 123 --body "Overall this moves parsing into one place."
ghvisualize-agent note 123 --file src/lib.rs --line 40 --body "Hot path: allocates per call."
ghvisualize-agent comment 123 --file src/lib.rs --start-line 40 --line 44 \
    --body "This can panic on empty input; return an error instead?"
ghvisualize-agent comment 123 --file src/old.rs --line 12 --side old --body "Why remove this check?"
ghvisualize-agent verdict 123 request-changes --body-file review.md
ghvisualize-agent list 123                       # or --json; remove 123 c3; clear 123
```

- **`repos` and `prs`** read the repositories from ghvisualize's
  configuration (including the Flatpak's and the snap's) and cache what they
  fetch for 10 minutes; `--refresh` fetches now, `--max-age` sets the limit.
- **Notes** are for you only: about the change in general, a file or lines.
- **Comments** are staged for posting on lines of the diff. The tool checks
  that the lines are in the diff (GitHub refuses comments elsewhere); `show`
  prints every line with its old and new number.
- **The verdict** is `approve`, `approve-with-comment` or `request-changes`
  with its text.
- `ghvisualize-agent --help`, `<command> --help` and `help all` describe
  every command, option and output format, so an agent can learn the tool
  from it alone.

Every draft that still waits for a decision (a verdict, or staged comments
neither posted nor left out) is a **review task** in a list above the
repository table, newest first: repository, PR, recommended verdict and
counts. **Review** opens the PR's diff with the draft, **Submit…** goes
straight to the submit dialog, and 🗑 discards the draft without posting
anything. A task disappears as soon as it is acted on, whatever you choose:
submitting any review from ghvisualize (recommended or not; staged comments
you did not post count as left out), reviewing the PR on GitHub directly
after the draft was written, or the PR being merged or closed (each task's
PR is checked when it appears and every 5 minutes). The draft keeps what
happened as its outcome, which `ghvisualize-agent list` shows.

### Questions from agents

An agent that runs on its own can ask you to decide something with
`ghvisualize-agent ask`: options to choose from (one or several), a written
answer (none, optional or required), and optionally the repository, pull
request and files and lines it is about:

```sh
ghvisualize-agent -R owner/repo ask --from release-bot --pr 42 \
    --ref src/net.rs:80-95 --title "Keep the lock?" \
    --body "Holding the lock across this await blocks other senders. Keep it?" \
    --option "Keep::simplest, slower" --option "Split::release before the await" \
    --wait            # blocks until you answer; exit 0 answered, 3 declined
```

Open questions are tasks at the top of the main window, and ghvisualize asks
for your attention when one arrives. **Answer…** shows the question, links
the pull request and shows the referenced lines from your clone; pick an
option and/or write an answer, or **Decline** (optionally with a reason) to
let the agent decide. An agent can add `--note` (a note to itself about
where it was, returned with the answer, so the answer makes sense even if
it, or another agent, comes back to it with no memory of asking) and
`--task tN` (the conversation it is working on, where the question then
shows). `ghvisualize-agent answer <id> [--wait]` gives the agent the
answer; `questions` lists them and `withdraw` takes one back.
Questions live in `~/.local/share/ghvisualize/questions/`
(`GHVISUALIZE_QUESTIONS_DIR` overrides it).

### Asking an agent, giving it a task

The other way round, **Agent → Ask an agent…** either asks a question
(the agent replies) or gives a task (the agent does the work and reports
when it is done; the dialog closes and you carry on). Either can be
addressed to one agent by name and be about a repository, pull request and
files and lines. **📎 Attach files…** picks files or screenshots (the
picker opens in your screenshots folder) to send along, with the first
message or a follow-up; the agent gets their full paths (`attached: <path>`
in `read`) and reads them where they are. Agents serving ghvisualize pick
them up; several can work side by side, since `take` lets exactly one of
them claim each item:

```sh
ghvisualize-agent inbox --from my-agent --wait --timeout 500   # exit 0: something to do
ghvisualize-agent take t1 --from my-agent                       # exit 5: another agent has it
ghvisualize-agent read t1                                       # whole conversation; marks it seen
ghvisualize-agent reply t1 --from my-agent --body "…"           # questions
ghvisualize-agent done t1 --from my-agent --body "…"            # tasks; --failed if it could not be done
```

**Save as draft** in the dialog keeps the question or task for later
instead of sending it, with its repository, pull request, lines and
attachments. Drafts are at the end of the task list, marked **DRAFT** (the
list's title counts them), and only you see them: `ghvisualize-agent` never
lists a draft, not even with `inbox --all`, and refuses to read, take or
answer one. **Edit…** opens the draft in the dialog, **Send** / **Give task**
sends it, and 🗑 deletes it for good. Once sent it is like any new question or
task: an agent waiting in `inbox --wait` gets it, and it counts as started at
that moment, not when you wrote it.

Your paired phones have the drafts too: there you can read, change, send and
delete them and write new ones (see [Phone sync](#phone-sync)). If a draft
changed on the phone while the dialog had it open here, saving does not
replace that version: the dialog says so and keeps your text as a new message.

In a pull request's diff, right-click a code line for **Ask an agent about
this line…** or **Give an agent a task about this line…**: the dialog opens
with the repository, pull request and line filled in and the line's code
quoted, ready for your text.

The task list shows conversations waiting for an agent greyed out: queued,
seen, or "<agent> is working on it". A reply or report turns one into a
task for you, and ghvisualize asks for your attention. **Read reply** /
**Read report** shows the whole conversation, where you ask further or add
instructions (it goes back to the same agent) or **Dismiss** it. Changes to
conversation and question files, by the app or by agents, are made under a
per-file lock, so simultaneous updates are never lost. Agents that poll with a name (`inbox --from NAME`) count as active for 20
minutes; the menu bar shows "N active agents", and clicking it lists each
agent with its last poll, whether it is waiting in the inbox right now, its
last action and the conversations it has taken (`ghvisualize-agent agents`
prints the same). Conversations live in
`~/.local/share/ghvisualize/conversations/` (`GHVISUALIZE_CONVERSATIONS_DIR`
overrides it), drafts too, with `"status": "draft"`: versions of ghvisualize
and `ghvisualize-agent` from before drafts skip those files.

In the diff window the draft appears as an "Agent review" panel with the
recommendation and general notes, and inline: teal agent notes and orange
staged comments below their lines. Click a staged comment's header line to
leave it out or include it again. **Submit review…** opens a dialog with the
verdict (approve, comment, request changes), the review text and the staged
comments, all editable, and posts them as one GitHub review. Posted comments
are marked in the draft and show up as GitHub threads. Items written for an
older head commit are flagged; GitHub posts them on that commit.

Drafts live in `~/.local/share/ghvisualize/reviews/<host>/<owner>/<repo>/<PR>.json`
(`GHVISUALIZE_REVIEWS_DIR` overrides it; on Windows under `%APPDATA%`). The
Flatpak reads the same directory, so a `ghvisualize-agent` installed on the
host works with it; inside Flatpak the tool runs as `flatpak run
--command=ghvisualize-agent org.radiotube.ghvisualize`. The snap keeps drafts
in its own data directory and ships the tool as `ghvisualize.agent`.

## Claude Code plan usage

With a claude.ai Pro, Max or Ultra plan, ghvisualize can show how much of
the plan's **5-hour** and **weekly** limits you have used, with the time to
each reset, as small bars in the menu bar. Hover them for details (local
reset times, how old the numbers are); click for the **Claude Code usage**
window.

There is no public API for plan usage, so the numbers come from Claude
Code: it passes them to its [status line](https://code.claude.com/docs/en/statusline)
command, and `ghvisualize-agent statusline` is such a command. ghvisualize
never changes Claude Code's settings; add this to `~/.claude/settings.json`
yourself, inside the top-level object:

```json
{
  "statusLine": {
    "type": "command",
    "command": "ghvisualize-agent statusline"
  }
}
```

Use the full path if `ghvisualize-agent` is not on Claude Code's `PATH`;
**Settings → Claude Code usage…** shows the entry for this installation
(with the full path, or the Flatpak's `flatpak run
--command=ghvisualize-agent org.radiotube.ghvisualize statusline`, or the
snap's `ghvisualize.agent statusline`) and a **Copy** button. Claude Code
runs the command at the start of a session and after each response; a
`refreshInterval` (seconds) is not needed, since the numbers only change
with responses. It prints a short status line for Claude Code to show
(`Opus · ctx 25% · 5h 42% · 7d 18%`) and keeps the limits in
`$XDG_RUNTIME_DIR/ghvisualize/claude-limits.json` (or `claude-limits.json` in
the data directory without `XDG_RUNTIME_DIR`; `GHVISUALIZE_CLAUDE_LIMITS_FILE`
overrides both). The file holds only the limits, when they changed and a
short hash per session; nothing of your prompts or transcripts. Already have
a status line script? `ghvisualize-agent statusline --help` shows how to pass
its input on.

Good to know:

- The numbers appear after a session's first response, and only for
  subscribers; with an API key there are none.
- Usage outside Claude Code (claude.ai, the Claude apps) counts towards the
  same limits but shows only after Claude Code's next response. When no
  session has had a response for 30 minutes the bars turn grey and say how
  old they are; a window whose reset time has passed disappears.
- Several sessions may run at once, each with the numbers from its own
  last response. A session repeating old numbers does not overwrite newer
  ones from another.
- Behind a Claude apps gateway with a spend limit, that limit shows too.
- **Settings → Show Claude Code plan usage** turns the bars off.

## Instance key

Every installation (one per user and machine) creates an **instance key** on
first start, like an SSH host key, so other apps, and later perhaps a phone,
can recognise this ghvisualize and talk to it securely. The key only signs:
connections will agree on their own encryption keys, so a stolen instance key
cannot decrypt past traffic. It is a hybrid of Ed25519 and ML-DSA-65 (FIPS 204,
post-quantum); a signature counts only if both halves verify.

- The private key is `instance/instance_key` in ghvisualize's data directory
  (mode 0600; refused if others can read it), and the public key is
  `instance/instance_key.pub`. Inside the snap, that's the snap's own data
  directory, so no extra access is needed.
- **Help → About** shows the fingerprint (`SHA256:…`), with a copy button.
- `ghvisualize-agent instance-key [--json]` prints the public key and
  fingerprint.

For store-and-forward transports (drop folders in an S3-compatible bucket,
for the phone app), each instance also has **receiving keys** for X-Wing
(X25519 + ML-KEM-768), published in certificates signed by the instance key.
They rotate weekly and are deleted after 30 days. A message is encrypted to
the recipient's current receiving key (HKDF-SHA256, ChaCha20-Poly1305) and
signed by the sender's instance key; the recipient checks the signature
against the sender's pinned key before decrypting (see `src/sealed.rs`).

**Settings → Phone pairing…** sets up the bucket (kept in `instance/s3.json`,
readable only by you; **Test connection** writes, lists, reads and deletes a
test object) and shows a pairing QR code. It holds the bucket details, a fresh
folder for the pairing, this desktop's fingerprint, a one-time secret and,
optionally, bucket keys for the phone (best limited to that folder). The
phone checks the desktop's full key in the bucket against the fingerprint and
answers with a request only the code's secret can make. You trust the phone
after comparing its fingerprint on both screens; paired phones are kept in
`instance/peers.json`.

### Phone sync

While ghvisualize runs, it syncs with every paired phone every 20 seconds;
`ghvisualize-agent phone-sync` does one sync on demand (for when the app is
not running). Each sync:

- sends the phone every pending question and open conversation that changed
  since it was last sent, and the final state of those the phone has that
  are no longer open (answered, declined, withdrawn, dismissed);
- applies what you did on the phone, as the app's own dialogs would:
  answering or declining a question, asking further in a conversation,
  dismissing one, notes, which become a new question for the agents, and
  writing, changing, sending or deleting a draft.
  What cannot be applied (the question was answered meanwhile, say) goes
  back to the phone as a note saying why;
- sends your **drafts** when they changed, to a phone whose app can show them
  (it asks for them);
- sends the **repository status** when it changed (read-only on the phone):
  for each monitored repository, the 20 most recently updated open pull
  requests (title, author, review state, CI, conflicts) and how many are
  open in all, the default branch's last 5 commits with their CI, and the
  local clone (branch, ahead/behind upstream, uncommitted files, last
  fetch). When nothing but the time changed, it goes out again at most
  hourly, so the phone can show how current it is;
- publishes this desktop's receiving key again when it rotates (weekly), and
  daily anyway, so the phone always has a current key to encrypt to.

The repository status comes from the window's refresh (every
`refresh_minutes`; F5 refreshes now). While a phone is paired, each refresh
also runs one light GraphQL query per repository for the pull requests and
commits, and reads the clone with `git` (no fetch, unless **Run git fetch on
refresh** is on). After a refresh the app saves the status in
`instance/repo-status.json`; `ghvisualize-agent phone-sync` sends that file
as it is and never asks GitHub itself. The status is bounded: at most 50
repositories, titles cut to 120 characters, and fewer pull requests per
repository when it would exceed 192 KiB.

**Settings → Phone pairing…** shows each phone's last sync and, under "Sync
activity", what the recent syncs did; when a sync fails, the menu bar says
"phone sync failed". What was sent to a phone is remembered in
`instance/sync-<id>.json`, the ids of its messages already taken (against
replays) in `instance/seen-<id>.json`.

Drafts on the phone (`src/phone_drafts.rs`):

- The phone gets the whole list, sealed like everything else: text, kind,
  title, attached files' paths, repository, pull request and lines. A draft
  you send or delete is not in the next list. Texts over 64 KiB are cut (the
  phone can send and delete those drafts, not change them), and of more than
  512 KiB of drafts only the newest go along.
- The phone changes a draft's text and kind; everything else stays. A new one
  can name a repository: the desktop looks it up in the repository status it
  sent and refuses one that is not there. It never takes a path from a phone.
- Each change names the version of the draft it was made to. If the draft was
  changed, sent or deleted here meanwhile, nothing is done and the phone gets
  a note; the app keeps your text.
- Each change has a request id, kept in the conversation's file and in
  `instance/sync-<id>.json`: the same request twice is done once.
- What the sync reports (also in `ghvisualize-agent phone-sync`) never quotes
  a draft.
- A phone app from before drafts gets none, and nothing else changes for it.
  To a desktop from before this, a newer app sends nothing about drafts and
  says that it needs a newer version.

The messages are UTF-8 JSON (`src/phone_sync.rs`, `src/phone_drafts.rs`,
`src/repo_status.rs`):

| Direction | Message |
|---|---|
| desktop → phone | `{"v":1,"type":"question","question":{…}}`: a question as `questions/<id>.json` has it |
| desktop → phone | `{"v":1,"type":"conversation","conversation":{…}}`: a conversation as `conversations/<id>.json` has it |
| desktop → phone | `{"v":1,"type":"repos","repos":{"at":…,"repos":[…]},"drafts_on":false}`: the repository status; `drafts_on` says whether this phone gets the drafts (absent before drafts on phones) |
| desktop → phone | `{"v":1,"type":"drafts","drafts":{"list":[{"id":"t5","rev":"…","kind":"task","title":"…","to":"…","context":{…},"text":"…","cut":true,"attachments":[…],"saved_at":"…"}],"more":3,"done":[{"request":"…","refused":"…"}]}}`: your drafts, how many older ones did not fit, and the phone's requests that were handled (`refused`: why one was not carried out) |
| either way | `{"v":1,"type":"text","body":"…"}`: a note |
| phone → desktop | `{"v":1,"type":"answer","question_id":"q3","status":"answered","choices":[…],"text":"…"}` (or `"declined"`) |
| phone → desktop | `{"v":1,"type":"reply","body":"…","conversation_id":"t3"}` |
| phone → desktop | `{"v":1,"type":"dismiss","conversation_id":"t3"}` |
| phone → desktop | `{"v":1,"type":"drafts-on"}`: asks for the drafts, in answer to `"drafts_on":false` |
| phone → desktop | `{"v":1,"type":"draft-save","body":"…","request":"…","kind":"task","repo":"o/app","clone":"app","send":false}`: a new question or task, kept as a draft or (`send`) sent; `repo` is optional, `clone` (the clone's folder) only when there are several |
| phone → desktop | `{"v":1,"type":"draft-save","body":"…","conversation_id":"t5","request":"…","rev":"…","kind":"task","send":false}`: changes the version `rev` of a draft, and sends it if `send` |
| phone → desktop | `{"v":1,"type":"draft-send","conversation_id":"t5","request":"…","rev":"…"}` |
| phone → desktop | `{"v":1,"type":"draft-delete","conversation_id":"t5","request":"…","rev":"…"}` |

## Installing

```sh
cargo build --release
sudo ./install.sh                 # binaries, desktop file and icons under /usr/local
sudo DESTDIR=/ ./install.sh       # ... or under /usr
```

The script installs `bin/ghvisualize`, `share/applications/ghvisualize.desktop`
and the icons in `share/icons/hicolor`. Variables:

| Variable         | Default             | Meaning                                         |
|------------------|---------------------|-------------------------------------------------|
| `DESTDIR`        | `/usr/local`        | Install prefix (`/` means `/usr`)               |
| `INSTALL_PREFIX` | empty               | Staging root for packaging (skips cache updates) |
| `INSTALL_OWNER`  | `-o root -g root`   | Owner flags for `install`; set empty for a user install |
| `INSTALL`        | `install`           | `install` program to use                        |

User-local install without root:

```sh
INSTALL_OWNER="" DESTDIR="$HOME/.local" ./install.sh
```

### Flatpak

```sh
flatpak install --user flathub org.freedesktop.Sdk//25.08 org.freedesktop.Platform//25.08 \
    org.freedesktop.Sdk.Extension.rust-stable//25.08
flatpak-builder --user --install --force-clean build-dir flatpak/flatpak.json
flatpak run org.radiotube.ghvisualize
```

Crates are vendored from `flatpak/cargo-sources.json`. Regenerate it after
changing `Cargo.lock`:

```sh
cratelist Cargo.lock --flatpak > flatpak/cargo-sources.json
```

The Flatpak runs the **host's** `gh` and `git` through `flatpak-spawn --host`
(hence `--talk-name=org.freedesktop.Flatpak`), so it uses your existing `gh`
login and needs both tools installed on the host. It keeps its own config in
`~/.var/app/org.radiotube.ghvisualize/config/ghvisualize/`.
It may also use `$XDG_RUNTIME_DIR/ghvisualize`
(`--filesystem=xdg-run/ghvisualize:create`), where `ghvisualize-agent
statusline` keeps [Claude Code's plan usage](#claude-code-plan-usage).

### Snap

```sh
snapcraft pack
sudo snap install --dangerous ./ghvisualize_*.snap
sudo snap connect ghvisualize:password-manager-service
ghvisualize.gh auth login    # add --hostname <host> for GitHub Enterprise
```

The snap is strictly confined, so it bundles `gh` and `git` from Ubuntu 24.04
instead of using the host's, and keeps its own `gh` login: run the bundled
`gh` as `ghvisualize.gh` to sign in. With `password-manager-service` connected
the token goes into your keyring, otherwise into the snap's own home. Until
you sign in, the GitHub columns show `n/a`, with the reason on hover.

The snap uses no desktop extension (egui needs no GTK): it bundles the few
windowing libraries it loads and takes GPU drivers from the `mesa-2404`
snap, which snapd installs with it through the `gpu-2404` interface.

The snap cannot read `~/.config/gh` or your ssh keys (the Snap Store holds
snaps that ask for that for manual review), so `git fetch` runs over HTTPS
with the `gh` login, also for clones whose remote uses ssh.

### Windows

The `Windows Build` workflow produces `ghvisualize-windows-x86_64.zip` (a
single statically linked `ghvisualize.exe`) and an NSIS installer
`ghvisualize-<version>-setup.exe`. It runs only when started by hand
(`gh workflow run windows.yml`) or as part of a release. To build locally with
the MSVC toolchain:

```powershell
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo build --release
```

`gh` and `git` must be installed and on `PATH` (e.g. `winget install GitHub.cli Git.Git`).

## Releasing

1. Bump the version in `Cargo.toml` (and run `cargo build` so `Cargo.lock`
   follows), `snap/snapcraft.yaml` and `flatpak/flatpak.json`. The
   *Check Versions* workflow fails on any mismatch; `release/check-release.sh
   <version>` checks the same locally.
2. Run *Check Snapcraft Token* (`gh workflow run check-snapcraft-token.yml`).
   The release refuses to start without a successful run in the last 24 hours.
3. Run *Release* from `master` with the version (`gh workflow run release.yml
   -f version=X.Y.Z`). It builds and tests the Linux tarball, snap, Flatpak and
   Windows zip and installer, and only if all succeed uploads the snap to the
   edge channel and creates the `vX.Y.Z` tag and GitHub release. If the Snap
   Store holds the upload for manual review, the release still goes ahead
   with a warning; the snap reaches edge once a reviewer approves it.
   The `snap` input leaves the snap out: `build only` builds and tests it
   without uploading (for instance when the store already has this version),
   `skip` doesn't build it, and neither needs the Snapcraft token check
   (`gh workflow run release.yml -f version=X.Y.Z -f snap="build only"`).

`flatpak/cargo-sources.json` and `DEPENDENCIES_LICENSE(.gz)` (shown under
Help → About) are regenerated by workflows whenever `Cargo.lock` changes on
`master`.

## License

Copyright (C) 2026 Jan-Espen Oversand <sigsegv@radiotube.org>

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE) for the full text.
