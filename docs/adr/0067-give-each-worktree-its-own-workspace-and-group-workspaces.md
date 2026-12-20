# Give each Worktree its own Workspace and group Workspaces

A Workspace that listed several Worktrees took one sidebar row and one position shortcut, so ⌃1–⌃9 could not reach each Worktree. Each Worktree is now its own Workspace pinned to its Worktree directory, and the sidebar gains Workspace Groups. A repository's Worktree Workspaces start in one Group, and any Workspace can join or leave any Group. This replaces the Tab-to-Worktree membership of [ADR 0020](0020-tag-tabs-by-worktree.md).

## Workspaces and Worktrees

- A Tab belongs to its Workspace only. A shell changing directory never moves a Tab or a Workspace between repositories or Worktrees.
- New Worktree creates a Workspace pinned to the new Worktree. Its SpaceTerm Core gives it the Group of the Workspace it was created from. When that Workspace is in no Group, the Core forms a Group named after the repository and puts both Workspaces in it.
- Remove Worktree deletes the Worktree's directory and kills every Workspace pinned at or inside it, after Close Confirmation names each of them. The Main Worktree cannot be removed.
- A Worktree appears in the sidebar only as a Workspace. New Workspace on a Worktree's directory opens it. [ADR 0068](0068-adopt-every-worktree-of-a-presented-repository.md) gives every Worktree of a presented repository its Workspace, however it was made.
- A Workspace's automatic name is its Pinned Directory's name, else its Root Pane's directory's name. A Main Worktree kept in a directory named `.bare` or `.git` takes its parent's name.

## Workspace Groups

- A Group is an identity and a name. Each Workspace carries at most one Group, retained by its own SpaceTerm Core with the Workspace. A client presents a Group as every Workspace it reaches that carries that identity. One Group can therefore span Machines, and every client shows the members it can reach. A client that reaches no member shows no Group.
- A Group exists while a Workspace carries it. A Group with one member remains; the last member leaving ends it.
- Groups never nest.
- Each name carries the time the person set it. Rename and Ungroup write to every member's Core the client reaches, and wait while any of those Machines is not connected. A client that reaches members with different names presents the newest and writes it to the others. Members on Machines the renaming client cannot reach keep the old name until another client copies it.
- Each client keeps its own order. A Group sits at the position of its first member in the client's Workspace order ([ADR 0021](0021-present-workspaces-from-several-servers-together.md)), and its members follow in that order. Collapse state stays on the client.
- Position shortcuts count Workspace rows top to bottom across the sidebar. Members of a collapsed Group keep their positions, and activating one expands its Group.
- ⌘N and ⌘O request no Group. A Workspace pinned at a Worktree root can join one through adoption under ADR 0068. New Workspace in Group and New Scratch Workspace in Group, which have no default shortcut, use the Active Workspace's Group.

## Compatibility

Removing Tab-to-Worktree membership changes the work protocol and `organization.json`, so it ships as work protocol 2 with Core Data Generation 3. [Its step](../../crates/spaceterm-core/src/migration/core_data/worktree_workspaces.rs) splits a Workspace whose Tabs name several Worktrees into one Workspace per Worktree, keeping each Tab, Pane and Terminal Session. The Main Worktree's part, or else the part of the first Tab that names a Worktree, keeps the Workspace's identity, name and Tabs with no Worktree. Each part is pinned to its Worktree, and the parts of each split Workspace form one new Group named after its repository. Each new part records in `split_from` the Workspace it split from. Only this step sets it and no edit changes it, so it still names the original after the part changes Group or another Workspace joins that Group. It exists only for the adoption below, and is removed with it once the Update Floors of [ADR 0064](0064-step-updates-through-update-floors-and-migrate-data-generations.md) pass Core Data Generation 3 and the client state generations that owe the adoption. A split that would pass the Workspace bound leaves its Workspace whole. The step keeps each retained edit outcome whose operation work protocol 2 still has, so a client that sends that edit again receives its outcome and nothing applies twice. It retires the outcomes of Close Tabs in a Worktree and Open Tab in a Worktree, with every outcome below them, which their clients already retired. A Worktree removal refused because a Workspace was pinned in it reads as a Worktree that changed since its review.

The retained copy of [ADR 0047](0047-keep-workspace-edits-unavailable-offline.md) now keeps each Workspace's Group. The CLI state and desktop state generations that add it also drop pending and retained edits that name one of those retired operations, read a retained pinned refusal as a changed Worktree under its sequence as the Core does, and make each client attach, at its first inventory from each Machine, exactly the Workspaces whose `split_from` names a Workspace it has attached.

For this major only, a client keeps no work protocol 1 code, which [ADR 0035](0035-negotiate-protocol-versions-per-connection.md) otherwise requires. A client that reaches a work protocol 1 Core reports it as the side to update and offers the Core update over the service lane, whose version is independent.

## Considered options

- Groups kept only on each client: groups could mix Machines freely, but a Group made on one device was absent on every other, including the default repository Group.
- Groups kept as one record in one Core: every client agreed, but a Group could hold only that Machine's Workspaces.
- Worktrees kept as rows inside a Workspace with their own position shortcuts: smaller, but a Worktree could not leave its repository's Group or join another.
