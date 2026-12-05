# Adopt every Worktree of a presented repository

Under [ADR 0067](0067-give-each-worktree-its-own-workspace-and-group-workspaces.md) only New Worktree gave a Worktree a Workspace, so a Worktree made with `git worktree add` or any other tool never reached the sidebar, although its SpaceTerm Core already listed it. How a Worktree was made no longer matters: each Core adopts every Worktree of a repository it presents, and its clients present what it adopts.

## Adoption in the Core

- A Core presents a repository while one of its Workspaces is pinned in it and the latest read of that Pinned Directory succeeded. It reads git only while a client subscribes, so adoption follows the next read after a client connects.
- Each Worktree that the repository's current listing names and no Workspace of the Core is pinned in gets a Workspace, as New Worktree would make it: pinned at the Worktree, with one Tab whose Root Pane starts there. It joins the Group of the first Workspace pinned in the repository that has one, else a new Group named after the repository that the first one joins too. A missing or bare Worktree gets none, and none is made past the Workspace bound.
- The Core remembers each Worktree it has seen presented, by its repository's Main Worktree and its root, in Workspace organization. A remembered Worktree is never adopted again, so a Workspace the person killed, or whose last Pane closed, stays gone while git lists its Worktree. Moving a Workspace to another Group or out of every Group keeps it pinned in its Worktree, so nothing is adopted and its Group stays as the person left it. A remembered Worktree that a current listing no longer names is forgotten, so a Worktree made again at the same path is adopted. A removal and a remake that both happen between two reads look like one Worktree, which stays unadopted.
- Adoption waits while any Worktree operation is pending. New Worktree's checkout reaches git before its Workspace exists, and Remove Worktree kills its Workspaces before git removes the checkout.
- Organization that predates adoption remembers no Worktree, so the first read of each presented repository adopts every Worktree it lists. Core Data Generation 4 adds the empty record.

## Presentation in clients

- A client attaches a Workspace that appears, since the last inventory it reconciled from that Machine, in a Group in which it has an attached member. This presents a Group as every member it reaches, as ADR 0067 intends, whether the Core adopted the Workspace or another client made it. A Workspace this client detached stays detached, because it was not new. A Workspace in no Group, or in a Group the client presents no member of, is never attached on its own.
- Each client keeps the Workspaces its last reconciled inventory held with its attachment choices, so a Workspace adopted while it was closed is attached when it next connects. Choices that predate adoption hold none, and their first inventory attaches nothing. The CLI state's generation 3 and the desktop state's generation 4 add the empty record. [ADR 0032](0032-keep-workspace-attachments-specific-to-each-client.md) otherwise stands.
- No protocol changes. Each Workspace already carries its Group and Pinned Directory on the wire.

## Missing Worktrees

A Workspace stays when git loses its Worktree, as [ADR 0031](0031-retain-workspace-organization-across-server-restarts.md) and ADR 0067 keep it. Its sidebar row shows Worktree Missing in place of the branch it last read when the read of its Pinned Directory failed and a current listing of its repository names that Worktree missing or no longer names it. A failed read alone changes nothing, because git can fail in a directory that still exists. Kill Workspace removes it.

## Considered options

- Adoption only on request, through an Open as Workspace action per listed Worktree: smaller, but a Worktree's presentation would still depend on how it was made.
- A Core-supplied adoption marker on the wire: exact for each adopted Workspace, but it needed a work protocol minor for facts the Group already carries.
- Re-adopting a killed Worktree's Workspace at once: every exit from its last shell would make a new one.
