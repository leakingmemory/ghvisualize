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

## License

Copyright (C) 2026 the ghvisualize authors.

This program is free software: you can redistribute it and/or modify it under
the terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version. See [LICENSE](LICENSE) for the full text.
