# Transfer files and folders between clients and Machines

A SpaceTerm Client could not move a file to or from a remote Machine: a drop on a Remote Pane was refused, and people fell back to `scp`. SpaceTerm adds one permanent Transfer primitive to the work protocol, SpaceTerm Core and libspaceterm. It copies files and folder trees in both directions, to the Core (upload) and from the Core (download), with progress, resume and cancel. Every client uses the same primitive: the desktop uploads dropped files into Upload Staging, the CLI copies either way with `spaceterm cp`, and a mobile client builds on libspaceterm later. [The transfer module](../../crates/spaceterm-protocol/src/transfer.rs) owns the wire types and their bounds.

Any paired client may transfer, under [ADR 0027](0027-trust-paired-clients-equally.md), because a paired client can already run commands in any shell. Files dropped on a Pane are the person's explicit grant of local authority over those files. A path that the Core returns grants none: the desktop only pastes it as text into the Pane.

## Requests

`Operation::Transfer` carries one transfer request, and `ReplyBody::Transfer` answers it with a reply or a typed error.

- `Capabilities` reports the directions, destination kinds, hash algorithms and entry kinds the Core knows, and its limits: parallel data streams, open transfers per client, entries and manifest bytes per transfer, and the retention of Staged Uploads and partial files. The limits belong to the Core, not to the protocol, so a client reads them here.
- `Upload` opens an upload with a destination and the first part of a manifest. Each manifest entry is a relative path and a file (size, hash, mode and modification time), a directory (mode and modification time) or a symlink (target). A manifest that does not fit in one request continues in `Append` requests.
- The destination is Upload Staging for a Pane or for the client, or a chosen path with `refuse` or `replace` for what exists there. A chosen path names an existing parent directory, and the manifest's top-level names are the final names. So `spaceterm cp a.png :~/p/hero.png` uploads the root `hero.png` into `~/p`.
- The reply to `Upload`, `Append` and `Resume` plans each file entry that has bytes: `Need` with an offset and a stream token, or `Have` when the Core already holds the file. Directories, symlinks and empty files need no plan, and the Core handles two entries with the same content itself. Plans, manifests and commit outcomes grow with the manifest, so they travel as bulk replies and never hold up a screen update.
- `Resume` returns fresh plans after a reconnect, a lost data stream, or the one restart after a hash mismatch. Each plan also says why that entry's last data stream stopped, if it did. Replies are authoritative for errors; progress is not.
- `Commit` asks the Core to verify every entry's hash, then place the entries. Its reply names the placed path of each top-level entry and gives each entry a status: `Placed`, `Existed` (kept under `refuse`), `NotPlaced` or `Failed` with its error. An entry that fails verification places nothing, and the upload stays open for `Resume`. Placement stops at the first failure, except for entries that already exist under `refuse`, and then the outcome is final: repeating `Commit` returns it again, which resolves a lost reply.
- A `Commit` travels ahead of file bytes, so it may arrive before the last bytes of its own data streams. The Core waits for them while bytes still arrive, and gives up on an entry after 10 seconds without one.
- `Download` names Machine paths and whether to recurse. Its reply is a manifest that lists each entry under the index of its requested path, with a source token and a stream token for each file. The client names each root after the path it requested, never after the manifest. `Pull` asks for one file from an offset, and its reply carries the file's hash after the last byte. The hash covers the whole file, so both sides read the bytes before the offset again: the client before it sends the `Pull`, and the Core after it opened the data stream, so neither waits on the other's reading. A source that changed during the copy fails with `source_changed`.
- `Cancel` discards the transfer's partial files. A client also sends it to release a finished download.

The Core pushes `CoreMessage::TransferProgress` at most about four times a second. For each entry it carries the bytes the Core has written durably and a phase: receiving, verifying or finishing. Progress only feeds a progress display.

## Open kinds

postcard cannot decode an enum variant it does not know, and the work protocol treats an unknown variant as a protocol violation. Destination kinds and entry kinds are therefore open: each travels as a tag and a length-prefixed body, and an unknown tag decodes as unknown. A hash is `<algorithm>:<hex digest>`, and only `blake3` is known. The Core refuses an unknown destination kind, entry kind or hash algorithm with a typed `unsupported`, and `Capabilities` lists the tags it knows. A known tag's body never changes; a new shape takes a new tag.

## Validation

The protocol bounds bytes only: path lengths, the tag alphabet `[a-z0-9_]` and length, hash length and encoded sizes. Breaking those is a protocol violation, like an undecodable frame. A manifest whose content is wrong is refused at open with the typed `invalid_entry`, never as a violation: an absolute path, an empty, `.` or `..` component, a NUL byte, a duplicate path, an entry below an entry that is not a directory, or a directory named after an entry below it. A manifest names a directory before its contents, or not at all. Entry counts, manifest bytes, open transfers and parallel streams are Core limits, exceeded as `capacity`.

## Data streams

File bytes never travel in work frames. A data stream carries one or more items back to back: a header frame with a stream token and an offset, then exactly the file's size minus that offset in raw bytes, then the next header or the end. The client writes upload headers as frame kind `0x0b` and the Core writes download headers as frame kind `0x4f`. Both carriers use the same framing, and errors travel in replies on the work connection, never on the data stream. The Core reads exactly the bytes a plan asked for, and takes what follows as the next header. A stream the Core stops, as one past its limit of parallel streams, says why in the entry's next plan.

- **Paired QUIC:** each data stream is its own one-way QUIC stream, labelled `3`, and terminal input on L0 stays ahead of it. A Core and a client allow these streams only after an admission that selected work 3.2.
- **Account-local IPC:** each data stream is a short-lived second connection on the same socket, admitted on the Transfer lane of [ADR 0035](0035-negotiate-protocol-versions-per-connection.md). It carries nothing else. The client opens it for downloads too: it names each file it wants there with an upload header, and the Core answers on the same connection with the download header and the bytes once the file's `Pull` arrives. The two wait 5 seconds for each other. The Transfer lane has its own budget of 16 connections, apart from the 64 work slots and still open when those are taken, and a client that finds it full tries again. The Core ends a data connection that moves no byte for 10 seconds.

[The data module](../../crates/spaceterm-client/src/connection/data.rs) owns the framing and the limit of parallel streams, and [ADR 0052](0052-carry-paired-connections-over-quic.md) the QUIC streams.

## The client library

libspaceterm runs a transfer for every client. [The transfer module](../../crates/spaceterm-client/src/transfer/mod.rs) owns its interface: `Transfers` starts an upload or a download and reports capabilities, and each `Transfer` yields progress, placed paths and the outcome, and can be cancelled or left to resume. A paired Machine and this account's own Machine each hand out their `Transfers`. Files are read and written through adapters, so a mobile app supplies its own file access; the filesystem adapters serve the desktop and the CLI.

- **Resume.** After a lost connection the library reconnects for as long as its caller allows, then asks for fresh plans and continues from the bytes the Core holds. If the Core forgot the transfer, as after a restart, it opens the transfer again, and the partial files still continue by digest. An `Append` whose reply was lost opens the transfer again the same way, since the Core may already hold its entries.
- **Failed streams.** A data stream that fails or that the Core stops is followed by `Resume`. A stop for `upload_in_progress` or `capacity` passes, so the library waits and asks again, by default for as long as the Core may take to give up a writer whose connection went silent. Streams that keep failing without the Core holding one byte more end the transfer.
- **Commit.** After a commit that placed nothing, the library sends a file whose hash failed once more, sends missing bytes again a few times, and treats any other failure as final. An upload that ends in a failure is cancelled on the Core, so it holds no place among the client's open transfers. A cancel while a commit runs tells the Core at once and still waits for the commit's reply, so what it placed is reported, not taken for cancelled.
- **Downloads.** The filesystem sink writes through the tree-safe writer the Core places uploads with. A file downloads into a hidden partial `.spaceterm-<16 hex>.part` beside its destination, named from the destination and the source token, so a rerun continues it and a changed source starts over. One download writes a partial at a time, from opening it until it is placed, and a second download of the same file gets `upload_in_progress`. A download the Core forgot, as after a restart, asks for its manifest again and continues each file from its partial while every entry and source token stay the same.

## The Core's storage

Upload Staging lives at `~/.local/state/<identity>/core/uploads`. A Staged Upload lands at `uploads/<pane>/<upload>/<name>`. `<pane>` is the first 16 hex characters of the Pane ID, or `cli-` and the first 16 hex characters of the Client Identity for an upload with no Pane. `<upload>` is a Core-created 16-hex-character ID that sorts by creation time. Upload Staging is a disposable cache: it is no Data Generation root, has no migration, and a format change deletes it.

- Partial files live at `uploads/.partial/<digest>-<size>`. A retry of the same file resumes from the last byte the Core wrote durably, from any client. Only one writer writes a partial at a time, and another gets `upload_in_progress`; only a `Resume` of the same transfer takes a partial over.
- Sending the same top-level file to the same owner under the same name again returns the existing Staged Upload, unless that Staged Upload expires within a day or the file changed. The Core remembers what it staged in memory, so after a restart the file is staged again.
- The Core checks the hash before it places a file. A mismatch discards the partial, and the client restarts that file once.
- A file never appears half-written at its destination, also across filesystems: the Core copies into a short temporary name beside the destination and renames it into place.
- `Cancel` discards partial files. A dropped connection, sleep or a deadline keeps them. A partial file without a byte goes when the last transfer lets go of it, as after an upload refused for space.
- The Core deletes Staged Uploads after 7 days and partial files after 24 hours, skipping partials a live transfer uses. It never deletes files sent to a chosen path.
- The Core refuses a transfer that would exhaust free space on the staging disk or the destination disk, counting bytes other transfers still owe and the copies placement makes of entries with the same content, with `insufficient_space`. It keeps one percent of the disk free, at least 64 MiB and at most 1 GiB.
- Placement walks every folder relative to an open directory without following links, refuses a symlink among an entry's ancestors, and `replace` replaces a symlink at the destination itself, never its target. An entry never lands on what the same transfer placed for another entry, as two names that differ only in case do on a case-insensitive filesystem: that entry fails with `destination_exists`. Transfers keep permissions without setuid and setgid, and modification times, but never ownership. A client writing a download applies the same rules, because a manifest from the Core is untrusted input there too.
- A symlink named as a source is followed. Links inside a folder are copied as links. Devices, FIFOs and sockets are skipped.
- Transfers live in the Core's memory. After a Core restart a client opens the transfer again, and its partial files still resume. Only open, uncommitted transfers count toward a client's limit. A transfer whose connection ended waits 10 minutes for its client, and makes room earlier when it never received a byte and a limit is reached. While it waits it gives its partial files up to a transfer that places the same file, so a rerun after a lost connection leaves no second copy behind. A transfer of a live connection counts as Core activity, so no idle restart cuts it.
- A download's source token is a keyed hash of the file's size, times and identity. Its key lies beside Upload Staging, so a token, and with it a client's partial download, survives a Core restart.

## Directory entries

The existing directory `List` read returns at most 1024 child directories, so a client could not expand a remote pattern such as `:~/logs/*.txt`. The `Entries` directory read lists every entry of one directory, bounded, with each name as bytes and its kind from `lstat`: file, directory, symlink, or other. For a symlink it also says whether the target is a directory, so pattern expansion can descend through it. The CLI expands remote patterns on the client with it.

## Errors

Transfer errors are typed codes: `insufficient_space`, `integrity_failed`, `upload_in_progress`, `destination_exists`, `parent_missing`, `not_a_directory`, `not_permitted`, `source_changed`, `unsupported`, `cancelled`, `not_found`, `invalid_entry`, `capacity` and `unavailable`. They never carry paths, names or contents, and every type that holds a path redacts it from its debug output.

## The desktop

A drop on a Remote Pane whose Core supports transfers uploads into that Pane's Upload Staging. Once every item of a drop is placed, also across the drop's transfers, the desktop pastes all of its quoted remote paths at once, in drop order, into the Terminal Session the files were dropped on. The paste waits until the Pane has Terminal Input Focus, and a Terminal Session that ended since takes nothing. Local Panes keep pasting local paths, and a Remote Pane whose Core has no transfers takes no drop.

A Pane may run several uploads at once. Dropped items that share a name upload as separate transfers, because one Staged Upload holds its items side by side. Closing the Pane cancels its uploads. [The Pane's upload module](../../src/ui/terminal_pane/uploads.rs) owns these rules.

A progress capsule at the bottom right of the Pane shows the uploads together: count, size, percentage and rate, with Cancel, and Try Again after a failure. It appears only if an upload is still running 500 ms after the drop, hashing included, and once shown it stays at least 1 second. After success it says so for 1 second before it leaves, also with Reduce Motion, which only drops the fade. A failure shows it at once, Cancel dismisses it at once, and Try Again keeps it visible. Cancel cancels every upload of the Pane. Try Again starts each failed upload over: its files are read again, and the Core continues the ones it partly holds.

## Compatibility

Transfers ship as work 3.2 under ADR 0035. A 3.1 client and a 3.2 Core still work together in both directions, with transfers unavailable. Senders gate every new message on the negotiated minor.
