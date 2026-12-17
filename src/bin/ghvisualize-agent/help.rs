//! Help texts. Written for agents that learn the tool from `--help` alone,
//! so each command's page is complete on its own.

pub const OVERVIEW: &str = "\
ghvisualize-agent: prepare a pull request review for a human reviewer

The tool records review notes, staged line comments and an overall verdict
in a local draft for one pull request. It never posts anything to GitHub.
The reviewer sees the draft live in the ghvisualize app (the pull request's
diff window), edits it there and decides what to post.

Usage:
  ghvisualize-agent [-C DIR] <command> <PR> [arguments] [options]
  ghvisualize-agent help [<command> | all]
  ghvisualize-agent <command> --help

Commands:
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

<PR> is the pull request number (\"123\" or \"#123\").

Global options:
  -C, --repo DIR   A local clone of the repository (default: the current
                   directory). The GitHub host, owner and name come from its
                   git remote (origin, or else the first remote).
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
  1. ghvisualize-agent show <PR>            read the change and line numbers
  2. note / comment for each finding        one finding per item
  3. ghvisualize-agent verdict <PR> ...     the overall recommendation
  4. ghvisualize-agent list <PR>            check the result

Output and exit status:
  Commands print a short confirmation (with the new item's id) on standard
  output. Warnings go to standard error. On failure the exit status is 1 and
  standard error says what was wrong; nothing is written then.

Run `ghvisualize-agent help <command>` for a command's details, or
`ghvisualize-agent help all` for everything at once.
";

pub const SHOW: &str = "\
ghvisualize-agent show: print a pull request for review

Usage:
  ghvisualize-agent [-C DIR] show <PR>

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
  ghvisualize-agent [-C DIR] note <PR> --body TEXT
  ghvisualize-agent [-C DIR] note <PR> --file PATH --body TEXT
  ghvisualize-agent [-C DIR] note <PR> --file PATH --line N [--start-line N]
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
  ghvisualize-agent [-C DIR] comment <PR> --file PATH --line N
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
  ghvisualize-agent [-C DIR] verdict <PR> approve
  ghvisualize-agent [-C DIR] verdict <PR> approve-with-comment --body TEXT
  ghvisualize-agent [-C DIR] verdict <PR> request-changes --body TEXT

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
  ghvisualize-agent [-C DIR] list <PR> [--json]

Prints the verdict and then each item as
  <id> <note|comment> <location>[ [posted]| [left out]]
followed by its text, indented by four spaces. The location is
\"general\", \"<path>\", \"<path>:<line>\" or \"<path>:<start>-<line>\", with
\" (old)\" for old-side lines. [posted] means the reviewer posted the comment;
[left out] means the reviewer excluded it from the review.

With --json, prints the draft file as JSON (or null when there is none):
  {
    \"version\": 1, \"host\": ..., \"owner\": ..., \"name\": ..., \"number\": 123,
    \"verdict\": {\"kind\": \"approve\" | \"approve-with-comment\" |
                \"request-changes\", \"body\": ..., \"commit\": <head sha>},
    \"items\": [{\"id\": \"c1\", \"kind\": \"note\" | \"comment\",
               \"path\": ..., \"line\": ..., \"start_line\": ...,
               \"side\": \"new\" | \"old\", \"body\": ..., \"commit\": <head sha>,
               \"status\": \"pending\" | \"skipped\" | \"posted\"}, ...],
    ...
  }
Absent fields (no path, no line, no verdict) are left out.

Example:
  ghvisualize-agent list 123 --json
";

pub const REMOVE: &str = "\
ghvisualize-agent remove: remove items from the draft

Usage:
  ghvisualize-agent [-C DIR] remove <PR> <ID>...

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
  ghvisualize-agent [-C DIR] clear <PR>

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

Requirements:
  gh (logged in for the repository's host) and git on PATH.
";

/// The help page of a command, if it exists.
pub fn command(name: &str) -> Option<&'static str> {
    Some(match name {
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

pub const COMMANDS: [&str; 7] = [
    "show", "note", "comment", "verdict", "list", "remove", "clear",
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
