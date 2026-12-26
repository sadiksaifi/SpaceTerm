# Focus SpaceTerm on terminal work

SpaceTerm presents no Git, GitHub, Worktree or Workspace Group features. Keeping the product focused on terminal work makes the interface and code smaller.

Existing Worktree Workspaces continue as ordinary Workspaces. The upgrade preserves Workspaces, Tabs, Panes, custom names, Pinned Directories, attachments and order. Files and directories on disk stay in place.

Work protocol 4.0 replaces Work 3 outright. Callers keep no Work 3 code under [ADR 0035](0035-negotiate-protocol-versions-per-connection.md). The CLI emits the `spaceterm.cli.v4` JSON envelope under [ADR 0055](0055-define-the-cli-output-contract-and-scope-model.md).

| Retained root | Oldest Data Generation | Current Data Generation |
| --- | --- | --- |
| Core data | 5 | 6 |
| CLI state | 3 | 4 |
| Desktop config | 3 | 4 |
| Desktop state | 4 | 5 |

All migration steps and fixtures below those oldest generations are retired. Older installs update through the Stepping Stone selected by the Update Floor computation in [ADR 0064](0064-step-updates-through-update-floors-and-migrate-data-generations.md).
