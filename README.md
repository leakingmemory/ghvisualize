# ghvisualize

A small egui desktop app that monitors a set of GitHub / GitHub Enterprise
repositories and shows open issues, pull requests and security alerts in one table.

All data comes from the `gh` CLI (`gh api` / `gh api graphql`) and `git`; no tokens
are handled by the app itself. Authenticate with `gh auth login` (add
`--hostname <ghe-host>` for Enterprise servers).

## Adding repositories

The input field accepts:

- `owner/repo` (github.com)
- `host/owner/repo` (e.g. a GHE host)
- a clone URL (`git@host:owner/repo.git`, `https://host/owner/repo`)
- a path to a local clone. The `origin` remote (or the first remote) picks the
  repo, and the table also shows branch, uncommitted files and ahead/behind.
  Adding a path for a repo that is already in the list attaches the clone to it.

## Columns

| Column        | Source                                                           |
|---------------|------------------------------------------------------------------|
| Issues        | GraphQL open issues (plus the unassigned count)                  |
| Pull requests | GraphQL open PRs: draft / approved / changes requested / awaiting review |
| Dependabot    | GraphQL `vulnerabilityAlerts`, by severity                       |
| Code scanning | REST `code-scanning/alerts?state=open`, by severity              |
| Secrets       | REST `secret-scanning/alerts?state=open`                         |
| Local clone   | `git status --porcelain=v2 --branch` (optionally after `git fetch`) |

Click a count to open the matching page in the browser. `n/a` means the
section could not be fetched. Hover over it to see why: usually the feature
is not enabled or you lack the access it needs. Security alerts generally
require admin or security-manager access to the repo.

Config (repo list, auto-refresh interval, git-fetch toggle) is stored in
`~/.config/ghvisualize/config.json`.

```sh
cargo run --release
```
