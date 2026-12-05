# Keep Workspace Attachments specific to each client

Each SpaceTerm Client chooses which Core-owned Workspaces it attaches and presents in its sidebar. Attach Workspace presents an existing Workspace, while Detach Workspace removes that client's attachment and leaves the Workspace and its Terminal Sessions running on its Machine, so attachment changes do not interrupt other clients.

[ADR 0022](0022-give-one-client-control-of-each-pane.md) defines how Detach Workspace releases Pane control.

Offline Detach Workspace follows [ADR 0047](0047-keep-workspace-edits-unavailable-offline.md).

Each client's attachment choices persist across quitting and relaunching that client. A detached Workspace stays detached until the person explicitly attaches it again; launching the client does not attach every Workspace available from its Machines. A Workspace that newly appears in a Group or repository with an attached member is attached under [ADR 0068](0068-adopt-every-worktree-of-a-presented-repository.md). The other exception is the upgrade to Workspace Groups under [ADR 0067](0067-give-each-worktree-its-own-workspace-and-group-workspaces.md): a client's first inventory from each Machine after it attaches each Workspace whose recorded origin is a Workspace the client has attached, whatever Group either is in by then, and none of a detached Workspace's parts.

A Workspace context menu offers Detach Workspace. The existing Workspace Switcher lists attached and detached Workspaces available from the client's connected Machines, using its existing filter and the Workspace creation Commands. Selecting an attached Workspace activates it; selecting a detached Workspace attaches and activates it, so attachment uses the same chooser as switching and creation.

The attached Workspace presents the Worktree information supplied by its owning SpaceTerm Core under [ADR 0031](0031-retain-workspace-organization-across-server-restarts.md); a sidebar entry does not transfer ownership of that information to the client.

The sidebar context menu offers Kill Workspace for both local and remote Workspaces. Close Confirmation states that the selected Workspace's Terminal Sessions end and its saved organization is permanently removed for every client. After confirmation, SpaceTerm Core performs that removal. SpaceTerm Core and its other Workspaces continue running, and repository files and Git Worktree directories remain on disk. Automatic restoration and saved client attachments cannot recreate a killed Workspace.

On macOS, Cmd+W closes the Focused Pane, Shift+Cmd+W closes the Active Tab, and Ctrl+Cmd+W runs the `kill_workspace` Command with Close Confirmation before Kill Workspace. Keymap resolution follows [ADR 0010](0010-resolve-the-keymap-from-host-defaults-and-retained-overrides.md). Detach Workspace has no default shortcut. [ADR 0023](0023-allow-confirmed-tab-closure-across-clients.md) owns close eligibility and final-close consequences.
