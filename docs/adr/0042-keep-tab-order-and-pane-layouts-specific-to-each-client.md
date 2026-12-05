# Share Tab order and keep Pane Layouts specific to each client

Each SpaceTerm Core owns its Workspace's Tab order. Clients present the order in Workspace Inventory and move a Tab with a shared edit. The destination is a zero-based Workspace index or a position beside another Tab. The edit keeps the Tab's identity and Panes. It leaves close approvals for the same Panes and Terminal Sessions valid.

The desktop's Tab bar displays every Tab of the Active Workspace in that order and sends moves relative to the landing Tab. Dropping a Pane into a gap creates its Tab at that position in one edit. The desktop uses its saved local arrangement until work admission establishes shared ordering.

Creating a Tab takes the same kinds of destination in the same edit, or none for after the last Tab. SpaceTerm Core refuses a destination beside a Tab the Workspace no longer has, or past its last Tab, and creates nothing. New Tab opens from the desktop's Active Tab, or from the Tab whose menu chose it. With the "Open new tabs next to the active tab" Client Setting on, it creates the Tab right after that Tab. With the setting on or off, closing a Tab that New Tab created, before activating another Tab, returns to the Tab it opened from, while that Tab exists and is not closing in the same change.

Each SpaceTerm Client owns its Pane Layouts, including Pane placement, Split axes, and Split ratios. Moving Panes within a Tab or resizing a Split on one client leaves other clients' layouts unchanged. These choices persist across client relaunches and computer reboots, outside ordinary preference import, export, and reset under [ADR 0039](0039-scope-settings-to-the-client-or-selected-server.md).

SpaceTerm Core retains Workspace, Tab, and Pane identities and membership, and Root Tab and Root Pane identities under [ADR 0031](0031-retain-workspace-organization-across-server-restarts.md). Creating or deleting a Tab or Pane changes shared membership, and every client reconciles its view while preserving its arrangement of surviving targets. Moving a Pane into a new or another Tab, and merging a Tab into another, also change shared membership. Every moved Pane keeps its identity and Terminal Session, and SpaceTerm Core records the side of the Pane it lands beside, so clients without a saved arrangement place it there. Swapping two Panes within a Tab is rearrangement. Rearrangement does not change SpaceTerm Core's Root Tab or Root Pane; root replacement remains a Core decision.

When a client has no saved arrangement for a Workspace, its Pane Layouts derive from the splits that created their Panes. SpaceTerm Core durably retains the creation information needed to produce this default for every surviving Pane.

A Tab created by another client appears without becoming active. A Pane created by a split on another client is inserted beside its source Pane in the receiving client's own Pane Layout, without changing focus or zoom state under [ADR 0041](0041-keep-each-clients-view-independent.md). The creator holds the new Pane's Active Client grant, and every client may use the Pane under [ADR 0069](0069-let-every-client-use-every-pane-and-size-it-by-its-active-client.md).

Pane control remains independent of arrangement.
