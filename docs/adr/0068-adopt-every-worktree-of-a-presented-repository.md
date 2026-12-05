# Adopt every Worktree of a presented repository

Under [ADR 0067](0067-give-each-worktree-its-own-workspace-and-group-workspaces.md) only New Worktree gave a Worktree a Workspace, so a Worktree made with `git worktree add` or any other tool never reached the sidebar, although its SpaceTerm Core already listed it. How a Worktree was made no longer matters: each Core adopts every Worktree of a repository it presents, and its clients present what it adopts.

## Adoption in the Core

- A Core presents a repository while one of its Workspaces is pinned in it and the latest read of that Pinned Directory succeeded. It reads git only while a client subscribes, so adoption follows the next read after a client connects.
- Each Worktree that the repository's listings name and no Workspace of the Core is pinned in gets a Workspace, as New Worktree would make it: pinned at the Worktree, with one Tab whose Root Pane starts there. A bare Worktree gets none, and none is made past the Workspace bound.
- Every successful listing of the repository decides together, because one directory can report a listing older than another's. A Worktree is adopted only while every listing names its directory present.
- Nothing is adopted while a Pinned Directory has no reading yet, since that pin may already be in a Worktree through a symbolic link or from a directory inside it.
- The new Workspace joins the Group of the first Workspace pinned in the repository that has one. When none has, it forms a Group named after the repository with the first, as New Worktree does, unless the Core already remembers a linked Worktree of that repository: the person then left the Group, and the new Workspace joins none.
- Adoption waits while any Worktree operation is pending. New Worktree's checkout reaches git before its Workspace exists, and Remove Worktree kills its Workspaces before git removes the checkout.

## Remembered Worktrees

- The Core remembers each Worktree it has presented, by its repository's Main Worktree and its root, in Workspace organization. New Worktree remembers its Worktree in the same change that makes its Workspace.
- A remembered Worktree is never adopted again, so a Workspace the person killed, or whose last Pane closed, stays gone while git lists its Worktree. Moving a Workspace to another Group, or out of every Group, keeps it pinned in its Worktree, so nothing is adopted and its Group stays as the person left it.
- A remembered Worktree is forgotten once no successful listing names its directory present, whether git dropped it or lists it missing. A Worktree made again at the same path is then adopted. A removal and a remake that both happen between two reads look like one Worktree, which stays unadopted.
- The record holds at most 512 Worktrees. A full record adopts nothing more instead of forgetting a choice.
- Organization that predates adoption remembers no Worktree, so the first read of each presented repository adopts every Worktree it lists. Core Data Generation 4 adds the empty record.

## Presentation in clients

- A client attaches a Workspace that appears, since the last inventory it reconciled from that Machine, in a Group in which it has an attached member, or pinned at a Worktree that a current listing names in a repository in which it has an attached Workspace. A Workspace this client detached stays detached, because it was not new.
- Each client keeps the Workspaces its last reconciled inventory held with its attachment choices, so a Workspace adopted while it was closed is attached when it next connects. Choices that predate adoption hold none, and their first inventory attaches nothing, so a Workspace another client's connection adopted before this client's first connection after the update waits in the Workspace Switcher. The CLI state's generation 3 and the desktop state's generation 4 add the empty record. [ADR 0032](0032-keep-workspace-attachments-specific-to-each-client.md) otherwise stands.
- No protocol changes. Each Workspace already carries its Group and Pinned Directory on the wire.

## Missing Worktrees

A Workspace stays when git loses its Worktree, as [ADR 0031](0031-retain-workspace-organization-across-server-restarts.md) and ADR 0067 keep it. Its sidebar row shows Worktree Missing in place of the branch it last read, and its accessible description includes it, when the read of its Pinned Directory failed and a current listing of the repository that read last placed it in names that Worktree missing or no longer names it. A failed read alone changes nothing, because git can fail in a directory that still exists. A Core restarted after the Worktree went away has no earlier read of the pin, so the row shows no branch instead. Kill Workspace removes it.

The Core watches each linked Worktree's root as well as its git directories, so deleting a checkout outside git, which changes no git directory, rereads its repository at once.

## Considered options

- Adoption only on request, through an Open as Workspace action per listed Worktree: smaller, but a Worktree's presentation would still depend on how it was made.
- A Core-supplied adoption marker on the wire: exact for each adopted Workspace, but it needed a work protocol minor for facts the Group and listings already carry.
- Seeding an upgraded client's last inventory from its retained copy: it needs a root migration step, which a lone document cannot take.
- Re-adopting a killed Worktree's Workspace at once: every exit from its last shell would make a new one.
