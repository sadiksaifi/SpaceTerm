# Let every client use every Pane and size it by its Active Client

Replaces [ADR 0022](0022-give-one-client-control-of-each-pane.md). One person moves between their own devices, so a Takeover Screen that waits for Take Over on each one only adds a click. Any SpaceTerm Client may type into any running Pane at any time, and no client shows a Takeover Screen. Every client of a Pane binds its own channel to the Pane's Terminal Session, and SpaceTerm Core keeps one binding per client connection. A claim of a Pane with a running Terminal Session always binds. [The Pane host](../../src/runtime/core_host/pane_host.rs) owns bindings and the Active Client.

## The Active Client

Each Pane has at most one Active Client: the client whose focus last landed on the Pane, or that last sent it input. Focus lands when a client launches onto the Pane, switches to its Tab, navigates to it, or brings its window forward. Input is keys, committed IME text, paste, and clicks, drags, touches or scrolling. Scrolling a client's own Scrollback Cache and selecting text stay in that client, so it sends `Activate` for them, at most once a second. Losing focus or disconnecting makes no other client Active; the next client to focus or use the Pane becomes Active.

The Terminal Session takes the Active Client's size. A client declares its size when it claims and whenever its Pane resizes, and SpaceTerm Core applies it only while that client is Active. A client without a size, such as the CLI, may type but never becomes Active and never resizes the Pane. A new Session that a client without a size starts uses the server default.

Native effects go to the Active Client only: OSC 52 clipboard requests, the bell and command notifications, and Reveal. A clipboard request still needs that client's Terminal Input Focus and its read permission under [ADR 0013](0013-order-terminal-clipboard-access-by-session-focus.md). Terminal semantics reach only the Active Client's channel; another client's demand waits until it becomes Active.

## Concurrent input

SpaceTerm Core takes each connection's messages under one lock, and a Terminal Session's worker writes accepted input in that order through one PTY writer. Input that two clients send at the same instant is applied in lock order, so nothing is lost and no paste is split: each paste is assembled on its channel before it is written. The Active Client is decided under the same lock, so the last client the lock admits is Active. Two people typing at once interleave their input, as in any shared terminal.

Each binding numbers its Input from 1. The Terminal Session counts every binding's Input in one Pane-wide sequence, and each channel's frames and progress report its own serials. A pointer event measured on another client's size only makes its client Active; the program never receives it at the wrong cell.

## Presentation

SpaceTerm Core keeps one screen per Terminal Session under [ADR 0050](0050-push-terminal-presentation-over-one-multiplexed-connection.md), so every client receives the same rows. A client that is not Active mirrors them at its normal cell size from the top-left corner: it crops a larger screen and leaves the rest of its Pane empty around a smaller one. Pointer input, Selection and links map onto the screen the client shows. No client shows who is Active, and the Pane Caption shows no observers. Each client still supplies its Client Name at admission, which [the admission messages](../../crates/spaceterm-protocol/src/protocol/admission.rs) carry unchanged and [the Client Name type](../../crates/spaceterm-protocol/src/pane/control.rs) bounds; no client presents another's.

## Lifecycle

A restored or not-started shell starts when any client first selects its Pane, and SpaceTerm Core starts it once under [ADR 0043](0043-start-restored-shells-on-first-use.md). A selection never starts a Session that ended in this server run; any client's Start Session does, under [ADR 0053](0053-keep-a-pane-whose-shell-exits-unsuccessfully.md). A background start binds its client without making it Active. A Pane's creator holds its Active Client grant until another client becomes Active, so an agent still closes its own idle Panes directly under [ADR 0023](0023-allow-confirmed-tab-closure-across-clients.md). Detach Workspace releases that client's bindings and its Active Client grants from that attachment. Releasing a channel releases its binding, and an Active Client that releases its channel stops being Active.

## Compatibility

Removing Take Over removes Work 2 types, so this ships as work protocol 3.0 under [ADR 0035](0035-negotiate-protocol-versions-per-connection.md). Like Work 2, Work 3 clients keep no Work 2 code: a Work 3 client names a Work 2 Core as the side to update and offers its update over the service lane, and a Work 3 Core refuses a Work 2 client. Core data generation 5 drops each Pane's retained observer presence under [ADR 0064](0064-step-updates-through-update-floors-and-migrate-data-generations.md). The CLI's JSON envelope becomes `spaceterm.cli.v3` under [ADR 0055](0055-define-the-cli-output-contract-and-scope-model.md): `pane send` and `pane run` lose `--take-over` and `--size`, `pane release` is gone, and listings, creations and close previews carry no control fields.
