"""Pin SpaceTerm to GPUI and AccessKit fork commits and the matching Rust toolchain.

Each fork keeps a `spaceterm` branch that is rebased onto upstream, which orphans the commits
SpaceTerm pinned before. A bump therefore keeps every commit it pins reachable through a
`pins/<commit>` marker tag on that fork.
"""

import argparse
import json
import re
import signal
import subprocess
import tomllib
from contextlib import contextmanager
from dataclasses import dataclass
from enum import Enum
from pathlib import Path
from typing import Protocol
from urllib.error import URLError
from urllib.request import urlopen

from spaceterm_tasks import ROOT, overrides
from spaceterm_tasks.processes import OWN_GROUP, stop_group


@dataclass(frozen=True)
class Fork:
    name: str
    url: str

    @property
    def repository(self) -> str:
        """The GitHub owner/name of the fork."""
        return self.url.removeprefix("https://github.com/")


GPUI = Fork("GPUI", overrides.GPUI_FORK)
ACCESSKIT = Fork("AccessKit", overrides.ACCESSKIT_FORK)
# The GPUI fork branch whose head a bump pins when no commit is given.
BRANCH = "spaceterm"
# Marker tags under this prefix keep pinned commits reachable after the fork branch is rebased.
PIN_PREFIX = "pins/"
EXPECTED = {
    ("dependencies", "gpui"),
    ("dependencies", "gpui_platform"),
    ('target.cfg(target_os = "linux").dependencies', "gpui_platform"),
    ('target.cfg(target_os = "macos").dependencies', "gpui_platform_macos"),
    ('target.cfg(target_os = "linux").dependencies', "gpui_renderer_wgpu"),
}
PATCH_SECTION = "patch.crates-io"
COMMIT_PATTERN = re.compile(r"[0-9a-f]{40}\Z")
FIELD_PATTERN = re.compile(r'\brev(\s*=\s*")([^"]*)(")')
INLINE_PATTERN = re.compile(r"^([ \t]*)([\w-]+)([ \t]*=[ \t]*\{)([^}\n]*)(\}[^\n]*)")
CHANNEL_PATTERN = re.compile(r'(?m)^([ \t]*channel[ \t]*=[ \t]*")([^"]*)("[^\n]*)$')
BASE_FILES = ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")
DEPENDENCY_SECTIONS = ("dependencies", "dev-dependencies", "build-dependencies")

# A dependency or patch entry in a manifest: its section and its name.
Entry = tuple[str, str]


class Failure(Enum):
    DIRTY_INPUTS = "commit or stash changes to workspace manifests, Cargo.lock, and rust-toolchain.toml before bumping"
    GIT_CHECK_FAILED = "could not check GPUI bump files in Git"
    METADATA_FAILED = "could not discover workspace manifests"
    INVALID_COMMIT = "expected a full 40-character lowercase hexadecimal commit"
    OVERRIDE_ACTIVE = "a local GPUI or AccessKit override is active; run mise run gpui:pinned and mise run accesskit:pinned"
    CONFIG_INVALID = "local Cargo configuration is invalid"
    DEPENDENCIES_UNEXPECTED = "fork dependency or patch set is unexpected"
    REFERENCES_INCONSISTENT = "fork references in workspace manifests are inconsistent"
    LOCK_INVALID = "fork entries in Cargo.lock are missing or inconsistent"
    TOOLCHAIN_INVALID = "Rust toolchain file has no channel"
    REMOTE_FAILED = "could not query the GPUI fork remote"
    BRANCH_MISSING = "the GPUI fork has no spaceterm branch"
    FORK_FETCH_FAILED = "could not fetch a file from the GPUI fork at that commit"
    FORK_MANIFEST_INVALID = "the GPUI fork Cargo.toml does not patch AccessKit from the AccessKit fork at one full commit"
    ACCESSKIT_PACKAGES_MISMATCH = (
        "the GPUI fork patches different AccessKit packages than SpaceTerm"
    )
    PIN_FAILED = "could not create the marker tag that keeps a pinned commit reachable"
    PIN_CONFLICT = "the marker tag for a pinned commit points at a different commit"
    UPDATE_FAILED = "cargo update failed for the fork packages"
    FORK_BYPASSED = "Cargo.lock lacks a fork package or also takes it from crates.io or a path"
    FILE_READ_FAILED = "could not read a GPUI bump input file"
    FILE_WRITE_FAILED = "could not write a GPUI bump file"
    RESTORE_FAILED = "rollback failed"


class BumpError(Exception):
    def __init__(self, kind: Failure, message: str | None = None):
        self.kind = kind
        super().__init__(message or kind.value)


class BumpCancelled(BaseException):
    """A termination request received during a bump."""


@dataclass(frozen=True)
class Change:
    old: str
    new: str


@dataclass(frozen=True)
class BumpResult:
    gpui: Change
    accesskit: Change
    toolchain: Change


def cancel_on_sigterm(signum, frame) -> None:
    raise BumpCancelled


@contextmanager
def sigterm_cancellation():
    previous = signal.getsignal(signal.SIGTERM)
    signal.signal(signal.SIGTERM, cancel_on_sigterm)
    try:
        yield
    finally:
        signal.signal(signal.SIGTERM, previous)


class Remote(Protocol):
    def branch_head(self, fork: Fork) -> str:
        """The commit at the head of the fork's spaceterm branch."""
        ...

    def file(self, fork: Fork, commit: str, path: str) -> str:
        """The contents of a file in the fork at a commit."""
        ...

    def keep_reachable(self, fork: Fork, commit: str) -> None:
        """Ensure the fork's pins/<commit> marker tag points at the commit."""
        ...


def gh_api(*arguments: str) -> subprocess.CompletedProcess[str] | None:
    try:
        return subprocess.run(
            ["gh", "api", *arguments], capture_output=True, text=True, check=False
        )
    except OSError:
        return None


class ForkRemote:
    def branch_head(self, fork: Fork) -> str:
        reference = f"refs/heads/{BRANCH}"
        try:
            result = subprocess.run(
                ["git", "ls-remote", fork.url, reference],
                check=True,
                capture_output=True,
                text=True,
            )
        except (OSError, subprocess.CalledProcessError) as error:
            raise BumpError(Failure.REMOTE_FAILED) from error
        heads = [
            line.split("\t", 1)[0]
            for line in result.stdout.splitlines()
            if line.endswith(f"\t{reference}")
        ]
        if not heads:
            raise BumpError(Failure.BRANCH_MISSING)
        if len(heads) != 1 or not COMMIT_PATTERN.fullmatch(heads[0]):
            raise BumpError(Failure.REMOTE_FAILED)
        return heads[0]

    def file(self, fork: Fork, commit: str, path: str) -> str:
        url = f"https://raw.githubusercontent.com/{fork.repository}/{commit}/{path}"
        try:
            with urlopen(url, timeout=30) as response:
                return response.read().decode("utf-8")
        except (OSError, URLError, UnicodeError) as error:
            raise BumpError(Failure.FORK_FETCH_FAILED) from error

    def keep_reachable(self, fork: Fork, commit: str) -> None:
        tag = f"{PIN_PREFIX}{commit}"
        created = gh_api(
            f"repos/{fork.repository}/git/refs",
            "-f",
            f"ref=refs/tags/{tag}",
            "-f",
            f"sha={commit}",
        )
        if created is not None and created.returncode == 0:
            return
        # Creation fails when the tag already exists; an existing tag must name the same commit.
        existing = gh_api(f"repos/{fork.repository}/git/ref/tags/{tag}")
        failed = f"{Failure.PIN_FAILED.value} on the {fork.name} fork"
        if existing is None or existing.returncode != 0:
            raise BumpError(Failure.PIN_FAILED, failed)
        try:
            target = json.loads(existing.stdout)["object"]["sha"]
        except (ValueError, KeyError, TypeError) as error:
            raise BumpError(Failure.PIN_FAILED, failed) from error
        if target != commit:
            raise BumpError(
                Failure.PIN_CONFLICT, f"{Failure.PIN_CONFLICT.value} on the {fork.name} fork"
            )


def read_file(path: Path) -> str:
    try:
        return path.read_text()
    except (OSError, UnicodeError) as error:
        raise BumpError(Failure.FILE_READ_FAILED) from error


def workspace_manifests(root: Path) -> tuple[str, ...]:
    try:
        result = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
            cwd=root,
            capture_output=True,
            text=True,
            check=True,
        )
        metadata = json.loads(result.stdout)
        members = set(metadata["workspace_members"])
        paths = {
            Path(package["manifest_path"]).resolve().relative_to(root.resolve()).as_posix()
            for package in metadata["packages"]
            if package["id"] in members
        }
        if (
            "Cargo.toml" not in paths
            or not paths
            or any(Path(path).name != "Cargo.toml" for path in paths)
        ):
            raise ValueError
    except (OSError, subprocess.CalledProcessError, ValueError, KeyError, TypeError) as error:
        raise BumpError(Failure.METADATA_FAILED) from error
    return ("Cargo.toml", *sorted(paths - {"Cargo.toml"}))


def require_clean_inputs(root: Path, files: tuple[str, ...]) -> None:
    # Compare the index with HEAD and the working tree with the index. A single
    # comparison against HEAD misses a staged change that the working copy reverses.
    for command in (
        ["git", "diff", "--quiet", "--cached", "HEAD", "--", *files],
        ["git", "diff", "--quiet", "--", *files],
    ):
        try:
            result = subprocess.run(
                command,
                cwd=root,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )
        except OSError as error:
            raise BumpError(Failure.GIT_CHECK_FAILED) from error
        if result.returncode == 1:
            raise BumpError(Failure.DIRTY_INPUTS)
        if result.returncode != 0:
            raise BumpError(Failure.GIT_CHECK_FAILED)


def restore_from_head(root: Path, files: tuple[str, ...]) -> None:
    restore = ("git", "restore", "--source=HEAD", "--staged", "--worktree", "--", *files)
    recovery = f"rollback failed; run {' '.join(restore)}"
    try:
        result = subprocess.run(
            list(restore),
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
    except BaseException as error:
        raise BumpError(Failure.RESTORE_FAILED, recovery) from error
    if result.returncode != 0:
        raise BumpError(Failure.RESTORE_FAILED, recovery)


def require_no_override(root: Path) -> None:
    config = root / ".cargo" / "config.toml"
    if not config.exists():
        return
    contents = read_file(config)
    try:
        cargo_config = tomllib.loads(contents)
    except tomllib.TOMLDecodeError as error:
        raise BumpError(Failure.CONFIG_INVALID) from error
    patches = cargo_config.get("patch", {})
    if not isinstance(patches, dict) or not isinstance(patches.get("crates-io", {}), dict):
        raise BumpError(Failure.CONFIG_INVALID)
    markers = [override.start.rstrip("\n") for override in (overrides.GPUI, overrides.ACCESSKIT)]
    if (
        any(marker in contents for marker in markers)
        or GPUI.url in patches
        or patches.get("crates-io", {}).keys() & overrides.ACCESSKIT_CRATES.keys()
    ):
        raise BumpError(Failure.OVERRIDE_ACTIVE)


def reference(entry: dict) -> str | None:
    value = entry.get("rev")
    return value if isinstance(value, str) else None


def fork_references(tables: dict[str, object], fork: Fork) -> dict[Entry, str | None]:
    """The rev of every entry in the tables that takes a package from the fork."""
    if any(not isinstance(entries, dict) for entries in tables.values()):
        raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
    return {
        (section, name): reference(entry)
        for section, entries in tables.items()
        if isinstance(entries, dict)
        for name, entry in entries.items()
        if isinstance(entry, dict) and entry.get("git") == fork.url
    }


def manifest_references(contents: str, root_manifest: bool) -> dict[Fork, dict[Entry, str | None]]:
    """Fork references in a workspace manifest, by fork.

    Every manifest may depend on the GPUI fork. Only the root manifest patches crates.io, so
    only it takes AccessKit from the AccessKit fork.
    """
    try:
        manifest = tomllib.loads(contents)
    except tomllib.TOMLDecodeError as error:
        raise BumpError(Failure.DEPENDENCIES_UNEXPECTED) from error
    sections: dict[str, object] = {name: manifest.get(name, {}) for name in DEPENDENCY_SECTIONS}
    targets = manifest.get("target", {})
    if not isinstance(targets, dict):
        raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
    for target, settings in targets.items():
        if not isinstance(settings, dict):
            raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
        sections.update(
            {f"target.{target}.{name}": settings.get(name, {}) for name in DEPENDENCY_SECTIONS}
        )
    references = {GPUI: fork_references(sections, GPUI)}
    if not root_manifest:
        return references
    if set(references[GPUI]) != EXPECTED:
        raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
    patches = manifest.get("patch", {})
    if not isinstance(patches, dict):
        raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
    references[ACCESSKIT] = fork_references(
        {PATCH_SECTION: patches.get("crates-io", {})}, ACCESSKIT
    )
    if not references[ACCESSKIT]:
        raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
    return references


def pin_references(contents: str, revisions: dict[Entry, str]) -> str:
    """Point each entry at its revision through its `rev` field."""

    def pinned(revision):
        return lambda field: "rev" + field[1] + revision + field[3]

    tables = {f"{section}.{name}": revision for (section, name), revision in revisions.items()}
    section = ""
    replaced = 0
    lines = []
    for line in contents.splitlines(keepends=True):
        if line.startswith("["):
            section = line.strip().strip("[]").replace("'", "")
        if section in tables and re.match(r"^\s*rev\s*=", line):
            line, count = FIELD_PATTERN.subn(pinned(tables[section]), line)
            if count != 1:
                raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
            replaced += 1
        match = INLINE_PATTERN.match(line)
        if match and (section, match[2]) in revisions:
            body, count = FIELD_PATTERN.subn(pinned(revisions[(section, match[2])]), match[4])
            if count != 1:
                raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
            line = line[: match.start(4)] + body + line[match.end(4) :]
            replaced += 1
        lines.append(line)
    if replaced != len(revisions):
        raise BumpError(Failure.DEPENDENCIES_UNEXPECTED)
    return "".join(lines)


def accesskit_commit(contents: str, packages: set[str]) -> str:
    """The AccessKit fork commit the GPUI fork's root manifest patches crates.io with."""
    try:
        manifest = tomllib.loads(contents)
    except tomllib.TOMLDecodeError as error:
        raise BumpError(Failure.FORK_MANIFEST_INVALID) from error
    patches = manifest.get("patch", {})
    entries = patches.get("crates-io", {}) if isinstance(patches, dict) else None
    if not isinstance(entries, dict):
        raise BumpError(Failure.FORK_MANIFEST_INVALID)
    found = {
        name: entry
        for name, entry in entries.items()
        if isinstance(entry, dict) and entry.get("git") == ACCESSKIT.url
    }
    revisions = {entry.get("rev") for entry in found.values()}
    if not found or len(revisions) != 1:
        raise BumpError(Failure.FORK_MANIFEST_INVALID)
    revision = revisions.pop()
    if not isinstance(revision, str) or not COMMIT_PATTERN.fullmatch(revision):
        raise BumpError(Failure.FORK_MANIFEST_INVALID)
    if set(found) != packages:
        raise BumpError(Failure.ACCESSKIT_PACKAGES_MISMATCH)
    return revision


def channel(contents: str) -> str:
    try:
        value = tomllib.loads(contents)["toolchain"]["channel"]
    except (tomllib.TOMLDecodeError, KeyError, TypeError) as error:
        raise BumpError(Failure.TOOLCHAIN_INVALID) from error
    if not isinstance(value, str) or not value:
        raise BumpError(Failure.TOOLCHAIN_INVALID)
    return value


def set_channel(contents: str, new_channel: str) -> tuple[str, str]:
    old_channel = channel(contents)
    updated, count = CHANNEL_PATTERN.subn(lambda match: match[1] + new_channel + match[3], contents)
    if count != 1:
        raise BumpError(Failure.TOOLCHAIN_INVALID)
    return old_channel, updated


def lock_packages(contents: str) -> list[dict]:
    """Every package entry in a Cargo.lock."""
    try:
        packages = tomllib.loads(contents)["package"]
    except (tomllib.TOMLDecodeError, KeyError, TypeError) as error:
        raise BumpError(Failure.LOCK_INVALID) from error
    if not isinstance(packages, list) or any(not isinstance(package, dict) for package in packages):
        raise BumpError(Failure.LOCK_INVALID)
    return packages


def lock_sources(contents: str, fork: Fork) -> dict[str, set[str]]:
    """The sources of every Cargo.lock package taken from the fork, by package name."""
    packages = lock_packages(contents)
    entries = [
        package
        for package in packages
        if isinstance(package.get("source"), str)
        and package["source"].startswith(f"git+{fork.url}?")
    ]
    if not entries or any(not isinstance(package.get("name"), str) for package in entries):
        raise BumpError(Failure.LOCK_INVALID)
    sources: dict[str, set[str]] = {}
    for package in entries:
        sources.setdefault(package["name"], set()).add(package["source"])
    return sources


def locked_reference(source: str, fork: Fork) -> str:
    """The rev a Cargo.lock source from the fork was requested with."""
    selector = source.removeprefix(f"git+{fork.url}?").split("#", 1)[0].split("=", 1)
    if len(selector) != 2 or selector[0] != "rev":
        raise BumpError(Failure.LOCK_INVALID)
    return selector[1]


def pinned_source(fork: Fork, commit: str) -> str:
    return f"git+{fork.url}?rev={commit}#{commit}"


def bypasses_forks(contents: str, required: dict[Fork, set[str]]) -> bool:
    """Whether a Cargo.lock lacks a package SpaceTerm takes from a fork or takes it elsewhere too.

    A crates.io or path copy of such a package has another source, or none, and builds without
    the fork. `lock_sources` checks the commit of the copies that come from the fork.
    """
    owners = {name: fork for fork, names in required.items() for name in names}
    found: set[str] = set()
    for package in lock_packages(contents):
        fork = owners.get(package.get("name"))
        if fork is None:
            continue
        source = package.get("source")
        if not isinstance(source, str) or not source.startswith(f"git+{fork.url}?"):
            return True
        found.add(package["name"])
    return found != set(owners)


def cargo_update(root: Path, packages: list[str]) -> None:
    command = ["cargo", "update"]
    for package in packages:
        command.extend(("--package", package))
    try:
        process = subprocess.Popen(
            command,
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=OWN_GROUP,
        )
    except OSError as error:
        raise BumpError(Failure.UPDATE_FAILED) from error
    try:
        returncode = process.wait()
    except BaseException:
        stop_group(process)
        raise
    if returncode != 0:
        raise BumpError(Failure.UPDATE_FAILED)


def bump(root: Path, commit: str | None, remote: Remote, update=cargo_update) -> BumpResult:
    """Pin the GPUI fork commit, or its spaceterm branch head, and the AccessKit commit it pins."""
    require_clean_inputs(root, (*BASE_FILES, ":(glob)**/Cargo.toml"))
    manifests = workspace_manifests(root)
    files = (*BASE_FILES, *(path for path in manifests if path != "Cargo.toml"))
    require_clean_inputs(root, files)
    if commit is not None and not COMMIT_PATTERN.fullmatch(commit):
        raise BumpError(Failure.INVALID_COMMIT)
    require_no_override(root)

    toolchain_path = root / "rust-toolchain.toml"
    lock_path = root / "Cargo.lock"
    manifest_contents = {path: read_file(root / path) for path in manifests}
    toolchain_contents = read_file(toolchain_path)
    lock_contents = read_file(lock_path)
    references = {
        path: manifest_references(contents, path == "Cargo.toml")
        for path, contents in manifest_contents.items()
    }
    old_refs = {}
    for fork in (GPUI, ACCESSKIT):
        values = {value for found in references.values() for value in found.get(fork, {}).values()}
        value = values.pop() if len(values) == 1 else None
        if value is None:
            raise BumpError(Failure.REFERENCES_INCONSISTENT)
        old_refs[fork] = value
    old_channel = channel(toolchain_contents)
    locked = {fork: lock_sources(lock_contents, fork) for fork in (GPUI, ACCESSKIT)}
    for fork, sources in locked.items():
        requested = {locked_reference(source, fork) for each in sources.values() for source in each}
        if requested != {old_refs[fork]}:
            raise BumpError(Failure.LOCK_INVALID)
    packages = {fork: {name for _, name in references["Cargo.toml"][fork]} for fork in locked}

    commits = {GPUI: commit if commit is not None else remote.branch_head(GPUI)}
    new_channel = channel(remote.file(GPUI, commits[GPUI], "rust-toolchain.toml"))
    commits[ACCESSKIT] = accesskit_commit(
        remote.file(GPUI, commits[GPUI], "Cargo.toml"), packages[ACCESSKIT]
    )
    _, new_toolchain = set_channel(toolchain_contents, new_channel)
    pinned_manifests = {
        path: pin_references(
            manifest_contents[path],
            {entry: commits[fork] for fork, entries in found.items() for entry in entries},
        )
        for path, found in references.items()
    }
    for fork in (GPUI, ACCESSKIT):
        remote.keep_reachable(fork, commits[fork])

    def lock_is_pinned(contents):
        return not bypasses_forks(contents, packages) and all(
            sources == {pinned_source(fork, commits[fork])}
            for fork in (GPUI, ACCESSKIT)
            for sources in lock_sources(contents, fork).values()
        )

    with sigterm_cancellation():
        try:
            for path, updated in pinned_manifests.items():
                if updated != manifest_contents[path]:
                    (root / path).write_text(updated)
            if new_toolchain != toolchain_contents:
                toolchain_path.write_text(new_toolchain)
            if not lock_is_pinned(lock_contents):
                try:
                    update(root, sorted({name for sources in locked.values() for name in sources}))
                    updated = read_file(lock_path)
                    bypassed = bypasses_forks(updated, packages)
                    if not bypassed and not lock_is_pinned(updated):
                        raise BumpError(Failure.UPDATE_FAILED)
                except Exception as error:
                    raise BumpError(Failure.UPDATE_FAILED) from error
                if bypassed:
                    raise BumpError(Failure.FORK_BYPASSED)
        except BaseException as error:
            restore_from_head(root, files)
            if isinstance(error, (BumpError, KeyboardInterrupt, SystemExit, BumpCancelled)):
                raise
            raise BumpError(Failure.FILE_WRITE_FAILED) from error
    return BumpResult(
        Change(old_refs[GPUI], commits[GPUI]),
        Change(old_refs[ACCESSKIT], commits[ACCESSKIT]),
        Change(old_channel, new_channel),
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "commit",
        nargs="?",
        help=f"full GPUI fork commit; defaults to the head of its {BRANCH} branch",
    )
    with sigterm_cancellation():
        try:
            args = parser.parse_args()
        except SystemExit:
            raise
        except (KeyboardInterrupt, BumpCancelled):
            parser.exit(130, "gpui:bump: cancelled\n")
        except BaseException:
            parser.exit(1, "gpui:bump: failed\n")
        try:
            result = bump(ROOT, args.commit, ForkRemote())
            print(f"GPUI fork: {result.gpui.old} -> {result.gpui.new}")
            print(f"AccessKit fork: {result.accesskit.old} -> {result.accesskit.new}")
            print(f"Rust toolchain: {result.toolchain.old} -> {result.toolchain.new}")
            print("Next: mise run validate on macOS and Linux")
        except BumpError as error:
            parser.exit(1, f"gpui:bump: {error}\n")
        except (KeyboardInterrupt, SystemExit, BumpCancelled):
            parser.exit(130, "gpui:bump: cancelled\n")
        except BaseException:
            parser.exit(1, "gpui:bump: failed\n")
