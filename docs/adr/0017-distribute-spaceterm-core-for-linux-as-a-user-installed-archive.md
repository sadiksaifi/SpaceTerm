# Distribute SpaceTerm Core for Linux as a user-installed archive

SpaceTerm Core for Linux, which contains the `spaceterm` CLI, ships as one x86_64 archive unpacked into the user's own directories, so it can replace itself without root and without a distribution package. The archive is built against glibc 2.35, which excludes musl and older distributions. Updates verify the signed feed and archive with the update keys of [ADR 0009](0009-distribute-tagged-releases-with-signed-updates.md).

[install.sh](../../packaging/install.sh) runs on Linux. Each release publishes its own copy, pinned to that release's version, and the copy downloads only from that release's tag. `--version` selects another explicit version. Before extracting or running a download, the installer checks its SHA-256 checksum and its Ed25519 signature under the current or backup key pinned in the script. The script lists its options and directories.
