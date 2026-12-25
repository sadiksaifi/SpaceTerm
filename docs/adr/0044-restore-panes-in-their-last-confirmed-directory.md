# Restore Panes in their last confirmed directory

For [restored shell startup](0043-start-restored-shells-on-first-use.md), SpaceTerm Core durably retains each Pane's last confirmed Current Directory on its own Machine. A restored shell starts there, or in the Pane's retained Starting Directory when no later directory was confirmed. SpaceTerm Core accepts directory information from the owning shell and revalidates filesystem authority before launch; reports from nested remote or container sessions cannot supply the restoration directory.

This policy preserves the restored Pane's directory independently of Workspace pinning and the directory selection used when explicitly creating a new Pane. If the target directory is unavailable, the Pane presents "Directory Unavailable" with Choose Directory and Try Again. Try Again revalidates the same target, and Choose Directory validates a replacement on the owning Machine and repairs that Pane without repinning the Workspace.

Recovery preserves the Pane and its Tab and Workspace identities.
