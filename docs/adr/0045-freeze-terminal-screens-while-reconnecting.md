# Freeze terminal screens while reconnecting

Unexpected connection loss freezes the last terminal screen and pauses input at once. Only a loss that nothing explains within one second shows "Reconnecting…" and Try Again. An announced SpaceTerm Core restart is not an unexpected loss, and neither is a confirmed Stop that SpaceTerm Core announced in its update facts: the Pane stays frozen without a notice until it shows the stopped state. Until its 180-second restart deadline the Pane keeps its frozen screen with input disabled and shows no notice. After the deadline the reconnect notice applies. Automatic recovery uses bounded backoff with input disabled. Interrupted input is discarded and never replayed.

Protocol failures and unconfirmed shell starts have a bounded recovery episode that retains the original typed cause across later transport failures. Sustained healthy traffic on the live connection renews recovery. Persistent failure presents its cause and explicit controls. Try Again observes passively; it never starts a replacement shell, restarts or updates SpaceTerm Core. An unconfirmed shell start remains guarded until its original outcome or evidence from the SpaceTerm Core run settles it.

Before enabling input, reconcile [Core state](0036-publish-workspace-changes-to-connected-clients.md) and bind the Pane again under [ADR 0069](0069-let-every-client-use-every-pane-and-size-it-by-its-active-client.md). Another client's use of the Pane during an interruption never exposes an older screen.

Account-local reconnect uses owning-account IPC authority. Remote reconnect, sleep recovery, relaunch, status reads and Pane Try Again use the saved pairing and pinned Machine ID of [ADR 0052](0052-carry-paired-connections-over-quic.md) exclusively. Revocation or identity mismatch requires explicit recovery; no SSH fallback or replacement enrollment runs. Client Identity preserves eligible personal state and grants no authority by itself.

One connection owner publishes status for the Workspace Window and Settings. Saved active intent may resume with bounded retries after relaunch. Its first attempt after launch may let the credential store ask the person; later automatic retries never ask, and saving or rendering an inactive connection starts nothing. Disconnect ends ordinary retries and preserves the Saved Connection and its Workspaces under [ADR 0047](0047-keep-workspace-edits-unavailable-offline.md). [Unpair Device](0038-unpair-devices-without-blocking-local-connection-removal.md) removes it; [offline edits and deferred releases](0047-keep-workspace-edits-unavailable-offline.md) retain their own outcomes.

[ADR 0050](0050-push-terminal-presentation-over-one-multiplexed-connection.md) judges connection health from traffic and pings on the live connection.

[ADR 0051](0051-predict-typed-characters-at-the-shells-line-editor.md) drops predicted characters when the connection is lost, so the frozen screen shows only what SpaceTerm Core confirmed.
