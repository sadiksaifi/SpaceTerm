# Adopt every Worktree of a presented repository

Under [ADR 0067](0067-give-each-worktree-its-own-workspace-and-group-workspaces.md) only New Worktree gave a Worktree a Workspace, so a Worktree made with `git worktree add` or any other tool never reached the sidebar, although its SpaceTerm Core already listed it. How a Worktree was made no longer matters: each Core adopts every Worktree of a repository it presents, and its clients present what it adopts.

## Adoption in the Core

- A Core presents a repository while one of its Workspaces is pinned in it and the latest read of that Pinned Directory succeeded. It reads git only while a client subscribes, so adoption follows the next read after a client connects.
- Each Worktree that the repository's listings name and no Workspace of the Core is pinned in gets a Workspace, as New Worktree would make it: pinned at the Worktree, with one Tab whose Root Pane starts there. A bare Worktree gets none, and none is made past the Workspace bound.
- Every successful listing of the repository decides together, because one directory can report a listing older than another's. A Worktree is adopted only while every listing names its directory present. A directory whose latest reading the Core could not hold within its publication bound, or whose held reading predates the last Worktree write, neither decides nor waits until it is read again.
- Nothing is adopted while a Pinned Directory has no reading yet, since that pin may already be in a Worktree through a symbolic link. A pin git could not place in a Worktree counts as presenting any Worktree it is inside.
- The new Workspace joins the Group of the first Workspace pinned in the repository that has one. When none has, it forms a Group named after the repository with the first, as New Worktree does, unless a Group gathered the repository's Worktrees before, by adoption or New Worktree: the person then ungrouped it, and the new Workspace joins none. The Core remembers up to 256 grouped repositories, forgetting the oldest first.
- Opening a Workspace at a Worktree root before adoption runs gives that checkout the same grouping as discovery. The first Workspace pinned at each other root joins the Group in place once its own read confirms the repository and root, provided it has never had a Group edit. A pin inside the same checkout does not form a Group with its root. If a grouped root’s read fails, it can still supply the Group when every held listing names it, even as missing. A pin last known to be outside Git, in another repository or in a different checkout cannot supply the Group. A Workspace that left a Group cannot start a new one through adoption.
- Adoption runs again only when the Core's git reading, its organization, or the set of readings that do not decide changes, and after organization is restored.
- Adoption waits while any Worktree operation is pending. New Worktree's checkout reaches git before its Workspace exists, and Remove Worktree kills its Workspaces before git removes the checkout.

## Remembered Worktrees

- The Core remembers each Worktree it has presented, by its repository's Main Worktree and its root, in Workspace organization. New Worktree remembers its Worktree in the same change that makes its Workspace.
- A remembered Worktree is never adopted again, so a Workspace the person killed, or whose last Pane closed, stays gone while git lists its Worktree. Moving a Workspace to another Group, or out of every Group, keeps it pinned in its Worktree, so nothing is adopted and its Group stays as the person left it.
- A remembered Worktree is forgotten once the repository has listings that decide and none names its directory present, whether git dropped it or lists it missing. Without one, nothing is forgotten. A Worktree made again at the same path is then adopted. A removal and a remake that both happen between two reads look like one Worktree, which stays unadopted.
- The record holds at most 512 Worktrees, and adoption leaves the last 64 to New Worktree. New Worktree refuses with its limit outcome before git runs when the record is full, so a Worktree the person made always keeps its choice. A full record adopts nothing more instead of forgetting a choice.
- Organization that predates adoption remembers no Worktree, so the first read of each presented repository adopts every Worktree it lists. Core Data Generation 4 adds the empty record.

## Presentation in clients

- A client attaches a Workspace that appears, since the last inventory it reconciled from that Machine, in a Group in which it has an attached member on any Machine it reaches, or pinned at a Worktree that a current listing names in a repository in which it has an attached Workspace. A Workspace this client attached or detached itself stays as it chose. A new Workspace that does not join yet stays new while facts that could join it are still to come: git has not placed its pin or an attached Workspace's pin, or another Machine that may present its Group has not published a live inventory. The client reconciles again when git facts or another Machine's presented Groups change.
- Each client keeps the Workspaces its last reconciled inventory held with its attachment choices, so a Workspace adopted while it was closed is attached when it next connects. Choices that predate adoption start from the retained copy of the client's last inventory for the same server and client. Without one they hold none, and their first inventory attaches nothing. The CLI state's generation 3 and the desktop state's generation 4 add the record. [ADR 0032](0032-keep-workspace-attachments-specific-to-each-client.md) otherwise stands.
- Attachment needs no protocol change. Each Workspace already carries its Group and Pinned Directory on the wire.

## Missing directories

When the Core reports a missing Pinned Directory that the desktop knows is a linked Worktree root, the desktop hides the Workspace from the sidebar. The Core keeps its organization and Terminal Sessions under [ADR 0031](0031-retain-workspace-organization-across-server-restarts.md). The Workspace Switcher can bring it back while the checkout is missing. A successful read of the restored checkout brings the row back for clients that still have it attached.

The desktop checks the current Worktree in the pin’s own listing and remembers whether the pin is a linked root for the life of the pin in this window. Only an unclassified pin can take its identity from another checkout’s listing. With no evidence, such as after both the desktop and Core restart and Git has dropped the Worktree, the row stays visible. Main Worktrees, pins below the root and ordinary directories also keep their rows.

- A Core that finds a directory it reads gone, or replaced by a file, reports the read failure `DirectoryMissing` instead of `Unavailable`. Work 2.1 appends it under [ADR 0035](0035-negotiate-protocol-versions-per-connection.md). A Core sends `Unavailable` in its place to a Work 2.0 peer.
- A visible sidebar row shows Worktree Missing, in the warning color, in place of the branch it last read when the Worktree its Pinned Directory was in is gone: the pin's read failed and a current listing of its repository names that Worktree missing or no longer names it, or the Core found the pin missing and the pin was that Worktree's root. It shows Directory Missing, in the same color, when the Core found the pin missing and nothing says its Worktree went with it, as for a directory inside a Worktree that remains, or after a Core restart. The row's accessible description and the collapsed title-bar chip say the same, and a Pane's screen reads the same rule for Worktree Missing.
- Any other failed read changes nothing, because git can fail in a directory that still exists.

The Core watches each linked Worktree's root and each Pinned Directory while it exists, as well as its git directories, so deleting one outside git, or replacing it by a file, which changes no git directory, rereads it and its repository at once. While a pin is missing, the Core watches its nearest existing ancestor nonrecursively. It follows the path as directories return, even if no other checkout can report a change.

## Considered options

- Adoption only on request, through an Open as Workspace action per listed Worktree: smaller, but a Worktree's presentation would still depend on how it was made.
- A Core-supplied adoption marker on the wire: exact for each adopted Workspace, but it repeated facts the Group and listings already carry.
- Inferring a missing directory from listings alone: it could not tell a bare repository's only linked checkout, or a pin after a Core restart, from a failed git read.
- Re-adopting a killed Worktree's Workspace at once: every exit from its last shell would make a new one.
