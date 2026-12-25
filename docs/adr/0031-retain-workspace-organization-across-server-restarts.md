# Retain Workspace organization across SpaceTerm Core restarts

Each SpaceTerm Core durably retains the shared organization within its Workspaces, including Workspace, Tab, and Pane identities and membership, custom Workspace names, Pinned Directories, and Root Tab and Root Pane identities. This organization survives Stop Core, crashes, forced termination, computer reboot, and power loss, so people do not have to rebuild their terminal setup; [ADR 0030](0030-start-servers-at-boot-independently-of-clients.md) defines the separate lifetime of live Terminal Sessions.

Client arrangements and the Core-supplied default for clients without a saved arrangement follow [ADR 0042](0042-keep-tab-order-and-pane-layouts-specific-to-each-client.md).

Each Tab belongs to one Workspace. A shell changing directory never moves its Tab. A Workspace's automatic name comes from its Pinned Directory, or from its Root Tab's Root Pane directory when unpinned.

Pane directory retention follows [ADR 0044](0044-restore-panes-in-their-last-confirmed-directory.md).

Intentional Workspace deletion follows [ADR 0032](0032-keep-workspace-attachments-specific-to-each-client.md).
