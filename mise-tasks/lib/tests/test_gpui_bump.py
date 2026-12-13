"""Exercise GPUI and AccessKit fork bumps in an isolated Git repository without network access."""

import io
import json
import os
import signal
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from spaceterm_tasks import gpui_bump as MODULE

GPUI_URL = "https://github.com/sadiksaifi/gpui"
ACCESSKIT_URL = "https://github.com/sadiksaifi/accesskit"
OLD_GPUI = "a" * 40
OLD_ACCESSKIT = "e" * 40
OTHER = "f" * 40
HEAD_GPUI = "b" * 40
NEW_GPUI = "c" * 40
NEW_ACCESSKIT = "d" * 40
ACCESSKIT_PACKAGES = (
    "accesskit",
    "accesskit_atspi_common",
    "accesskit_consumer",
    "accesskit_macos",
    "accesskit_unix",
)


def field(reference):
    return f'rev = "{reference}"'


def manifest(gpui=OLD_GPUI, accesskit=OLD_ACCESSKIT):
    patches = "".join(
        f'{name} = {{ git = "{ACCESSKIT_URL}", {field(accesskit)} }}\n'
        for name in ACCESSKIT_PACKAGES
    )
    return f'''[package]
name = "fixture"
version = "0.1.0"

[patch.crates-io]
block = {{ path = "third_party/block" }}
{patches}
[dependencies]
gpui = {{ git = "{GPUI_URL}", {field(gpui)} }}
gpui_platform = {{ git = "{GPUI_URL}", {field(gpui)}, features = ["font-kit"] }}
serde = "1.0"
other = {{ git = "https://example.com/other", tag = "{OLD_GPUI}" }}

[target.'cfg(target_os = "linux")'.dependencies]
gpui_platform = {{ git = "{GPUI_URL}", {field(gpui)}, features = ["wayland", "x11"] }}

[target.'cfg(target_os = "linux")'.dependencies.gpui_renderer_wgpu]
git = "{GPUI_URL}"
{field(gpui)}

[target.'cfg(target_os = "macos")'.dependencies.gpui_platform_macos]
git = "{GPUI_URL}"
{field(gpui)}
'''


def member_manifest(gpui=OLD_GPUI):
    return f'''[package]
name = "fixture-ui"
version = "0.1.0"

[dependencies]
gpui = {{ git = "{GPUI_URL}", {field(gpui)} }}

[dev-dependencies]
gpui = {{ git = "{GPUI_URL}", {field(gpui)}, features = ["test-support"] }}
'''


def fork_manifest(revision=NEW_ACCESSKIT, packages=ACCESSKIT_PACKAGES):
    patches = "".join(
        f'{name} = {{ git = "{ACCESSKIT_URL}", rev = "{revision}" }}\n' for name in packages
    )
    return f'[workspace]\nmembers = ["crates/gpui"]\n\n[patch.crates-io]\n{patches}'


TOOLCHAIN = '[toolchain]\nchannel = "1.98.1"\nprofile = "minimal"\ncomponents = ["rustfmt"]\n'
FORK_TOOLCHAIN = '[toolchain]\nchannel = "1.99.0"\n'
MEMBER = "crates/fixture-ui/Cargo.toml"
OTHER_MEMBER = "crates/fixture-core/Cargo.toml"
GPUI_PACKAGES = (
    "gpui",
    "gpui_platform",
    "gpui_platform_apple",
    "gpui_platform_macos",
    "gpui_renderer_wgpu",
)
FILES = ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", OTHER_MEMBER, MEMBER)


def lockfile(gpui=OLD_GPUI, accesskit=OLD_ACCESSKIT):
    def source(url, reference):
        return f"git+{url}?rev={reference}#{reference}"

    packages = [
        f'[[package]]\nname = "{name}"\nversion = "0.2.0"\nsource = "{source(url, reference)}"\n'
        for url, reference, names in (
            (GPUI_URL, gpui, GPUI_PACKAGES),
            (ACCESSKIT_URL, accesskit, ACCESSKIT_PACKAGES),
        )
        for name in names
    ]
    packages.append("""[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
""")
    return "version = 4\n\n" + "\n".join(packages)


class StubRemote:
    """Serves the GPUI fork at any commit and records every request, marker tags included."""

    def __init__(self, observe_pin=None):
        self.head = HEAD_GPUI
        self.files = {"rust-toolchain.toml": FORK_TOOLCHAIN, "Cargo.toml": fork_manifest()}
        self.pin_failure = None
        self.observe_pin = observe_pin
        self.queries = []

    def branch_head(self, fork):
        self.queries.append(("head", fork.url))
        return self.head

    def file(self, fork, commit, path):
        self.queries.append(("file", fork.url, commit, path))
        return self.files[path]

    def keep_reachable(self, fork, commit):
        self.queries.append(("pin", fork.url, commit))
        if self.observe_pin:
            self.observe_pin()
        if self.pin_failure:
            raise MODULE.BumpError(self.pin_failure)

    def pins(self):
        return [query for query in self.queries if query[0] == "pin"]


class GpuiBumpTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        (self.root / MEMBER).parent.mkdir(parents=True)
        (self.root / OTHER_MEMBER).parent.mkdir(parents=True)
        (self.root / OTHER_MEMBER).write_text(
            '[package]\nname = "fixture-core"\nversion = "0.1.0"\n'
        )
        self.commit_fixture(manifest(), member_manifest(), lockfile())
        self.remote = StubRemote()
        self.updates = []
        self.update = self.record_update
        self.target = None

    def commit_fixture(self, root_manifest, member, lock, toolchain=TOOLCHAIN):
        (self.root / "Cargo.toml").write_text(root_manifest)
        (self.root / MEMBER).write_text(member)
        (self.root / "Cargo.lock").write_text(lock)
        (self.root / "rust-toolchain.toml").write_text(toolchain)
        self.commit_all()

    def commit_all(self):
        subprocess.run(["git", "add", *FILES], cwd=self.root, check=True)
        subprocess.run(
            [
                "git",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-qm",
                "fixture",
            ],
            cwd=self.root,
            check=True,
        )

    def record_update(self, root, packages):
        self.updates.append((root, packages))
        (root / "Cargo.lock").write_text(lockfile(self.target, NEW_ACCESSKIT))

    def bump(self, commit=NEW_GPUI):
        self.target = commit if commit is not None else self.remote.head
        original_run = subprocess.run

        def run(command, **kwargs):
            if command[:2] == ["cargo", "metadata"]:
                self.assertEqual(
                    command, ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"]
                )
                packages = [
                    {"id": path, "manifest_path": str(self.root / path)}
                    for path in ("Cargo.toml", OTHER_MEMBER, MEMBER)
                ]
                metadata = {
                    "packages": packages,
                    "workspace_members": [item["id"] for item in packages],
                }
                return subprocess.CompletedProcess(
                    command, 0, stdout=json.dumps(metadata), stderr=""
                )
            return original_run(command, **kwargs)

        with patch.object(MODULE.subprocess, "run", run):
            return MODULE.bump(self.root, commit, self.remote, self.update)

    def snapshot(self):
        return tuple((self.root / name).read_bytes() for name in FILES)

    def assert_failure_preserves_files(self, kind, commit=NEW_GPUI):
        before = self.snapshot()
        with self.assertRaises(MODULE.BumpError) as raised:
            self.bump(commit)
        self.assertEqual(raised.exception.kind, kind)
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(self.updates, [])

    def assert_pinned(self, gpui, accesskit=NEW_ACCESSKIT, channel="1.99.0"):
        self.assertEqual((self.root / "Cargo.toml").read_text(), manifest(gpui, accesskit))
        self.assertEqual((self.root / MEMBER).read_text(), member_manifest(gpui))
        self.assertEqual((self.root / "Cargo.lock").read_text(), lockfile(gpui, accesskit))
        self.assertEqual(
            (self.root / "rust-toolchain.toml").read_text(), TOOLCHAIN.replace("1.98.1", channel)
        )

    def test_bump_pins_both_forks_to_new_commits(self):
        result = self.bump()
        self.assertEqual(
            result,
            MODULE.BumpResult(
                MODULE.Change(OLD_GPUI, NEW_GPUI),
                MODULE.Change(OLD_ACCESSKIT, NEW_ACCESSKIT),
                MODULE.Change("1.98.1", "1.99.0"),
            ),
        )
        self.assert_pinned(NEW_GPUI)
        root_manifest = (self.root / "Cargo.toml").read_text()
        self.assertEqual(root_manifest.count(f'rev = "{NEW_ACCESSKIT}"'), len(ACCESSKIT_PACKAGES))
        self.assertEqual(root_manifest.count(f'rev = "{NEW_GPUI}"'), 5)
        self.assertEqual(self.updates, [(self.root, sorted((*GPUI_PACKAGES, *ACCESSKIT_PACKAGES)))])
        self.assertEqual(
            self.remote.queries,
            [
                ("file", GPUI_URL, NEW_GPUI, "rust-toolchain.toml"),
                ("file", GPUI_URL, NEW_GPUI, "Cargo.toml"),
                ("pin", GPUI_URL, NEW_GPUI),
                ("pin", ACCESSKIT_URL, NEW_ACCESSKIT),
            ],
        )

    def test_bump_defaults_to_the_branch_head(self):
        result = self.bump(None)
        self.assertEqual(result.gpui, MODULE.Change(OLD_GPUI, HEAD_GPUI))
        self.assert_pinned(HEAD_GPUI)
        self.assertEqual(self.remote.queries[0], ("head", GPUI_URL))
        self.assertEqual(
            self.remote.pins(),
            [("pin", GPUI_URL, HEAD_GPUI), ("pin", ACCESSKIT_URL, NEW_ACCESSKIT)],
        )

    def test_bump_replaces_pinned_revisions(self):
        old_gpui, old_accesskit = "1" * 40, "2" * 40
        self.commit_fixture(
            manifest(old_gpui, old_accesskit),
            member_manifest(old_gpui),
            lockfile(old_gpui, old_accesskit),
        )
        result = self.bump()
        self.assertEqual(result.gpui, MODULE.Change(old_gpui, NEW_GPUI))
        self.assertEqual(result.accesskit, MODULE.Change(old_accesskit, NEW_ACCESSKIT))
        self.assert_pinned(NEW_GPUI)

    def test_marker_tags_are_requested_for_both_forks_before_any_write(self):
        original = self.snapshot()
        observed = []
        self.remote.observe_pin = lambda: observed.append(self.snapshot())
        self.bump()
        self.assertEqual(observed, [original, original])
        self.assertEqual(
            self.remote.pins(), [("pin", GPUI_URL, NEW_GPUI), ("pin", ACCESSKIT_URL, NEW_ACCESSKIT)]
        )

    def test_marker_tag_failures_preserve_files(self):
        for kind in (MODULE.Failure.PIN_FAILED, MODULE.Failure.PIN_CONFLICT):
            with self.subTest(kind=kind):
                self.remote = StubRemote()
                self.remote.pin_failure = kind
                self.assert_failure_preserves_files(kind)
                self.assertEqual(self.remote.pins(), [("pin", GPUI_URL, NEW_GPUI)])

    def test_invalid_commits_are_rejected(self):
        original = self.snapshot()
        for commit in (
            "",
            "c" * 7,
            "c" * 39,
            "c" * 41,
            "C" * 40,
            "g" * 40,
            "c" * 39 + "\n",
            "spaceterm-2026-09-26",
            "٣" * 40,
        ):
            with self.subTest(commit=commit):
                with self.assertRaises(MODULE.BumpError) as raised:
                    self.bump(commit)
                self.assertEqual(raised.exception.kind, MODULE.Failure.INVALID_COMMIT)
                self.assertEqual(self.snapshot(), original)
        self.assertEqual(self.remote.queries, [])

    def test_fork_accesskit_revision_must_be_one_full_commit(self):
        mixed = fork_manifest() + f'extra = {{ git = "{ACCESSKIT_URL}", rev = "{"e" * 40}" }}\n'
        for contents in (
            "[workspace\n",
            "[workspace]\n",
            fork_manifest().replace(f'rev = "{NEW_ACCESSKIT}"', f'tag = "{OLD_ACCESSKIT}"'),
            fork_manifest("d" * 12),
            fork_manifest().replace(
                f'accesskit = {{ git = "{ACCESSKIT_URL}", rev = "{NEW_ACCESSKIT}" }}',
                f'accesskit = {{ git = "{ACCESSKIT_URL}", rev = "{"e" * 40}" }}',
            ),
            fork_manifest().replace(
                f'git = "{ACCESSKIT_URL}", rev = "{NEW_ACCESSKIT}"', 'path = "../accesskit"'
            ),
            mixed,
        ):
            with self.subTest(contents=contents):
                self.remote = StubRemote()
                self.remote.files["Cargo.toml"] = contents
                self.assert_failure_preserves_files(MODULE.Failure.FORK_MANIFEST_INVALID)
                self.assertEqual(self.remote.pins(), [])

    def test_fork_accesskit_packages_must_match_spaceterm_patches(self):
        for packages in (ACCESSKIT_PACKAGES[1:], (*ACCESSKIT_PACKAGES, "accesskit_windows")):
            with self.subTest(packages=packages):
                self.remote = StubRemote()
                self.remote.files["Cargo.toml"] = fork_manifest(packages=packages)
                self.assert_failure_preserves_files(MODULE.Failure.ACCESSKIT_PACKAGES_MISMATCH)
                self.assertEqual(self.remote.pins(), [])

    def test_disagreeing_accesskit_patches_refuse_bump(self):
        contents = manifest().replace(
            f'accesskit_unix = {{ git = "{ACCESSKIT_URL}", rev = "{OLD_ACCESSKIT}" }}',
            f'accesskit_unix = {{ git = "{ACCESSKIT_URL}", rev = "{OTHER}" }}',
        )
        self.commit_fixture(contents, member_manifest(), lockfile())
        self.assert_failure_preserves_files(MODULE.Failure.REFERENCES_INCONSISTENT)
        self.assertEqual(self.remote.queries, [])

    def test_missing_accesskit_patches_refuse_bump(self):
        contents = "".join(
            line for line in manifest().splitlines(keepends=True) if ACCESSKIT_URL not in line
        )
        self.commit_fixture(contents, member_manifest(), lockfile())
        self.assert_failure_preserves_files(MODULE.Failure.DEPENDENCIES_UNEXPECTED)
        self.assertEqual(self.remote.queries, [])

    def test_lock_that_disagrees_with_manifests_refuses_bump(self):
        self.commit_fixture(manifest(), member_manifest(), lockfile(accesskit=OTHER))
        self.assert_failure_preserves_files(MODULE.Failure.LOCK_INVALID)
        self.assertEqual(self.remote.queries, [])

    def test_unstaged_change_refuses_bump(self):
        (self.root / "Cargo.toml").write_text(manifest() + "\n# local change\n")
        self.assert_failure_preserves_files(MODULE.Failure.DIRTY_INPUTS)
        self.assertEqual(self.remote.queries, [])

    def test_staged_change_refuses_bump(self):
        (self.root / "Cargo.lock").write_text(lockfile() + "\n# staged change\n")
        subprocess.run(["git", "add", "Cargo.lock"], cwd=self.root, check=True)
        self.assert_failure_preserves_files(MODULE.Failure.DIRTY_INPUTS)
        self.assertEqual(self.remote.queries, [])

    def test_staged_change_reversed_in_working_copy_refuses_bump(self):
        toolchain = self.root / "rust-toolchain.toml"
        toolchain.write_text(TOOLCHAIN.replace("1.98.1", "1.98.0"))
        subprocess.run(["git", "add", "rust-toolchain.toml"], cwd=self.root, check=True)
        toolchain.write_text(TOOLCHAIN)
        with self.assertRaises(MODULE.BumpError) as raised:
            self.bump()
        self.assertEqual(raised.exception.kind, MODULE.Failure.DIRTY_INPUTS)
        self.assertEqual(toolchain.read_text(), TOOLCHAIN)
        self.assertEqual(self.remote.queries, [])

    def test_member_manifest_change_refuses_bump(self):
        (self.root / MEMBER).write_text(member_manifest() + "\n# local change\n")
        self.assert_failure_preserves_files(MODULE.Failure.DIRTY_INPUTS)
        self.assertEqual(self.remote.queries, [])

    def test_disagreeing_gpui_references_refuse_bump(self):
        self.commit_fixture(manifest(), member_manifest(OTHER), lockfile())
        self.assert_failure_preserves_files(MODULE.Failure.REFERENCES_INCONSISTENT)
        self.assertEqual(self.remote.queries, [])

    def test_local_overrides_preserve_files(self):
        config = self.root / ".cargo" / "config.toml"
        config.parent.mkdir()
        for contents in (
            f'[patch."{GPUI_URL}"]\ngpui = {{ path = "/tmp/gpui/crates/gpui" }}\n',
            '[patch.crates-io]\naccesskit = { path = "/tmp/accesskit/accesskit" }\n',
            "\n# BEGIN SpaceTerm local AccessKit patches (added newline)\n"
            "# END SpaceTerm local AccessKit patches\n",
        ):
            with self.subTest(contents=contents):
                config.write_text(contents)
                self.assert_failure_preserves_files(MODULE.Failure.OVERRIDE_ACTIVE)
                self.assertEqual(self.remote.queries, [])

    def test_unexpected_dependency_set_preserves_files(self):
        self.commit_fixture(
            manifest().replace("gpui_platform =", "different ="), member_manifest(), lockfile()
        )
        self.assert_failure_preserves_files(MODULE.Failure.DEPENDENCIES_UNEXPECTED)
        self.assertEqual(self.remote.queries, [])

    def test_remote_toolchain_without_channel_preserves_files(self):
        self.remote.files["rust-toolchain.toml"] = '[toolchain]\nprofile = "minimal"\n'
        self.assert_failure_preserves_files(MODULE.Failure.TOOLCHAIN_INVALID)
        self.assertEqual(self.remote.pins(), [])

    def test_repeated_bump_is_idempotent(self):
        self.bump()
        self.commit_all()
        after_first = self.snapshot()
        result = self.bump()
        self.assertEqual(
            result,
            MODULE.BumpResult(
                MODULE.Change(NEW_GPUI, NEW_GPUI),
                MODULE.Change(NEW_ACCESSKIT, NEW_ACCESSKIT),
                MODULE.Change("1.99.0", "1.99.0"),
            ),
        )
        self.assertEqual(self.snapshot(), after_first)
        self.assertEqual(len(self.updates), 1)

    def test_lock_left_at_another_revision_rolls_back(self):
        original = self.snapshot()

        def stale_update(root, packages):
            (root / "Cargo.lock").write_text(lockfile(NEW_GPUI, "e" * 40))

        self.update = stale_update
        with self.assertRaises(MODULE.BumpError) as raised:
            self.bump()
        self.assertEqual(raised.exception.kind, MODULE.Failure.UPDATE_FAILED)
        self.assertEqual(self.snapshot(), original)

    def test_lock_that_takes_a_fork_package_from_elsewhere_rolls_back(self):
        registry = 'source = "registry+https://github.com/rust-lang/crates.io-index"\n'

        def replaced(name, source):
            """The pinned lockfile with `name` taken from `source` instead of its fork."""
            lock = lockfile(NEW_GPUI, NEW_ACCESSKIT)
            start = lock.index(f'name = "{name}"\n')
            end = lock.index("source = ", start)
            end = lock.index("\n", end) + 1
            return lock[:start] + lock[start:end].split("source = ", 1)[0] + source + lock[end:]

        def added(name, source):
            """The pinned lockfile with another copy of `name` taken from `source`."""
            copy = f'\n[[package]]\nname = "{name}"\nversion = "0.3.0"\n{source}'
            return lockfile(NEW_GPUI, NEW_ACCESSKIT) + copy

        def removed(name):
            """The pinned lockfile without `name`."""
            lock = lockfile(NEW_GPUI, NEW_ACCESSKIT)
            start = lock.index(f'[[package]]\nname = "{name}"\n')
            end = lock.index("\n\n", start) + 2
            return lock[:start] + lock[end:]

        cases = {
            "AccessKit adapter from crates.io": replaced("accesskit_unix", registry),
            "AccessKit adapter from a path": replaced("accesskit_unix", ""),
            "AccessKit copy from crates.io": added("accesskit_macos", registry),
            "AccessKit package missing": removed("accesskit_consumer"),
            "GPUI package from crates.io": replaced("gpui_renderer_wgpu", registry),
            "GPUI copy from a path": added("gpui_platform", ""),
            "GPUI package missing": removed("gpui_platform_macos"),
        }
        for case, lock in cases.items():
            with self.subTest(case=case):
                original = self.snapshot()

                def bypassing_update(root, packages, lock=lock):
                    (root / "Cargo.lock").write_text(lock)

                self.update = bypassing_update
                with self.assertRaises(MODULE.BumpError) as raised:
                    self.bump()
                self.assertEqual(raised.exception.kind, MODULE.Failure.FORK_BYPASSED)
                self.assertEqual(self.snapshot(), original)

    def test_failed_update_rolls_back_and_retry_succeeds(self):
        original = self.snapshot()
        successful_update = self.update

        def fail_update(root, packages):
            (root / "Cargo.lock").write_text("partial lockfile\n")
            raise MODULE.BumpError(MODULE.Failure.UPDATE_FAILED)

        self.update = fail_update
        with self.assertRaises(MODULE.BumpError) as raised:
            self.bump()
        self.assertEqual(raised.exception.kind, MODULE.Failure.UPDATE_FAILED)
        self.assertEqual(self.snapshot(), original)
        self.update = successful_update
        self.assertEqual(self.bump().gpui.new, NEW_GPUI)
        self.assert_pinned(NEW_GPUI)

    def test_toolchain_write_failure_rolls_back(self):
        original = self.snapshot()
        original_write = Path.write_text

        def fail_toolchain_write(path, contents, *args, **kwargs):
            if path == self.root / "rust-toolchain.toml":
                raise OSError("injected write failure")
            return original_write(path, contents, *args, **kwargs)

        with patch.object(Path, "write_text", fail_toolchain_write):
            with self.assertRaises(MODULE.BumpError) as raised:
                self.bump()
        self.assertEqual(raised.exception.kind, MODULE.Failure.FILE_WRITE_FAILED)
        self.assertEqual(self.snapshot(), original)

    def test_sigint_during_update_rolls_back(self):
        original = self.snapshot()

        def interrupt_update(root, packages):
            (root / "Cargo.lock").write_text("partial lockfile\n")
            raise KeyboardInterrupt

        self.update = interrupt_update
        with self.assertRaises(KeyboardInterrupt):
            self.bump()
        self.assertEqual(self.snapshot(), original)

    @unittest.skipUnless(os.name == "posix", "requires POSIX signals")
    def test_sigterm_during_update_rolls_back(self):
        original = self.snapshot()

        def interrupt_update(root, packages):
            (root / "Cargo.lock").write_text("partial lockfile\n")
            os.kill(os.getpid(), signal.SIGTERM)

        self.update = interrupt_update
        with self.assertRaises(MODULE.BumpCancelled):
            self.bump()
        self.assertEqual(self.snapshot(), original)

    def test_system_exit_during_update_rolls_back(self):
        original = self.snapshot()

        def interrupt_update(root, packages):
            (root / "Cargo.lock").write_text("partial lockfile\n")
            raise SystemExit(2)

        self.update = interrupt_update
        with self.assertRaises(SystemExit):
            self.bump()
        self.assertEqual(self.snapshot(), original)

    def test_failed_restore_reports_recovery_command_and_retry_succeeds(self):
        original = self.snapshot()
        successful_update = self.update

        def fail_update(root, packages):
            (root / "Cargo.lock").write_text("partial lockfile\n")
            raise MODULE.BumpError(MODULE.Failure.UPDATE_FAILED)

        self.update = fail_update
        original_run = subprocess.run
        restores = []

        def fail_restore(command, **kwargs):
            if command[:2] == ["git", "restore"]:
                restores.append(command)
                return subprocess.CompletedProcess(command, 1)
            return original_run(command, **kwargs)

        with patch.object(MODULE.subprocess, "run", fail_restore):
            with self.assertRaises(MODULE.BumpError) as raised:
                self.bump()
        self.assertEqual(raised.exception.kind, MODULE.Failure.RESTORE_FAILED)
        self.assertEqual(len(restores), 1)
        recovery_command = f"git restore --source=HEAD --staged --worktree -- {' '.join(FILES)}"
        self.assertIn(recovery_command, str(raised.exception))
        self.assertNotEqual(self.snapshot(), original)

        output = io.StringIO()
        with patch.object(sys, "argv", ["gpui:bump", NEW_GPUI]):
            with patch.object(MODULE, "bump", side_effect=raised.exception):
                with redirect_stderr(output), self.assertRaises(SystemExit) as exit_result:
                    MODULE.main()
        self.assertNotEqual(exit_result.exception.code, 0)
        self.assertEqual(output.getvalue(), f"gpui:bump: rollback failed; run {recovery_command}\n")

        subprocess.run(recovery_command.split(), cwd=self.root, check=True)
        self.assertEqual(self.snapshot(), original)
        self.update = successful_update
        self.assertEqual(self.bump().gpui.new, NEW_GPUI)

    def test_cli_reports_both_forks_and_the_toolchain(self):
        for argv, commit in ((["gpui:bump"], None), (["gpui:bump", NEW_GPUI], NEW_GPUI)):
            with self.subTest(argv=argv):
                result = MODULE.BumpResult(
                    MODULE.Change(OLD_GPUI, NEW_GPUI),
                    MODULE.Change(OLD_ACCESSKIT, NEW_ACCESSKIT),
                    MODULE.Change("1.98.1", "1.99.0"),
                )
                output = io.StringIO()
                with patch.object(sys, "argv", argv):
                    with patch.object(MODULE, "bump", return_value=result) as bump:
                        with redirect_stdout(output):
                            MODULE.main()
                self.assertEqual(bump.call_args.args[1], commit)
                self.assertEqual(
                    output.getvalue(),
                    f"GPUI fork: {OLD_GPUI} -> {NEW_GPUI}\n"
                    f"AccessKit fork: {OLD_ACCESSKIT} -> {NEW_ACCESSKIT}\n"
                    "Rust toolchain: 1.98.1 -> 1.99.0\n"
                    "Next: mise run validate on macOS and Linux\n",
                )

    def test_cli_reports_cancellation_without_traceback(self):
        for interruption in (KeyboardInterrupt, SystemExit(2), MODULE.BumpCancelled):
            with self.subTest(interruption=interruption):
                output = io.StringIO()
                with patch.object(sys, "argv", ["gpui:bump", NEW_GPUI]):
                    with patch.object(MODULE, "bump", side_effect=interruption):
                        with redirect_stderr(output), self.assertRaises(SystemExit) as raised:
                            MODULE.main()
                self.assertEqual(raised.exception.code, 130)
                self.assertEqual(output.getvalue(), "gpui:bump: cancelled\n")

    def test_cargo_update_scopes_the_command_to_lockfile_packages(self):
        with patch.object(MODULE.subprocess, "Popen") as popen:
            popen.return_value.wait.return_value = 0
            MODULE.cargo_update(self.root, list(GPUI_PACKAGES))
        command = ["cargo", "update"]
        for name in GPUI_PACKAGES:
            command.extend(("--package", name))
        popen.assert_called_once_with(
            command,
            cwd=self.root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=os.name == "posix",
        )

    def test_cargo_child_is_stopped_after_interruption(self):
        with patch.object(MODULE.subprocess, "Popen") as popen:
            process = popen.return_value
            process.pid = 12345
            process.poll.side_effect = [None, 0]
            process.wait.side_effect = [KeyboardInterrupt, 0]

            def killpg(pgid, signum):
                # The group is gone once the leader exits after SIGTERM.
                if signum == 0:
                    raise ProcessLookupError

            with patch.object(os, "killpg", side_effect=killpg, create=True) as signals:
                with self.assertRaises(KeyboardInterrupt):
                    MODULE.cargo_update(self.root, list(GPUI_PACKAGES))
        if os.name == "posix":
            self.assertEqual(signals.call_args_list[0].args, (12345, signal.SIGTERM))
            self.assertNotIn(
                (12345, signal.SIGKILL), [call.args for call in signals.call_args_list]
            )
        else:
            process.terminate.assert_called_once_with()


class ForkRemoteTests(unittest.TestCase):
    """Check the GitHub adapter's commands and replies with Git and gh replaced."""

    def run_remote(self, replies, action):
        commands = []

        def run(command, **kwargs):
            commands.append(command)
            returncode, stdout = replies.pop(0)
            if kwargs.get("check") and returncode:
                raise subprocess.CalledProcessError(returncode, command)
            return subprocess.CompletedProcess(command, returncode, stdout=stdout, stderr="")

        with patch.object(MODULE.subprocess, "run", run):
            action(MODULE.ForkRemote())
        return commands

    def pin_commands(self, commit):
        return [
            [
                "gh",
                "api",
                "repos/sadiksaifi/accesskit/git/refs",
                "-f",
                f"ref=refs/tags/pins/{commit}",
                "-f",
                f"sha={commit}",
            ],
            ["gh", "api", f"repos/sadiksaifi/accesskit/git/ref/tags/pins/{commit}"],
        ]

    def test_marker_tag_is_created(self):
        commands = self.run_remote(
            [(0, "{}")], lambda remote: remote.keep_reachable(MODULE.ACCESSKIT, NEW_ACCESSKIT)
        )
        self.assertEqual(commands, self.pin_commands(NEW_ACCESSKIT)[:1])

    def test_existing_marker_tag_at_the_same_commit_succeeds(self):
        existing = json.dumps({"object": {"sha": NEW_ACCESSKIT, "type": "commit"}})
        commands = self.run_remote(
            [(1, ""), (0, existing)],
            lambda remote: remote.keep_reachable(MODULE.ACCESSKIT, NEW_ACCESSKIT),
        )
        self.assertEqual(commands, self.pin_commands(NEW_ACCESSKIT))

    def test_existing_marker_tag_at_another_commit_conflicts(self):
        existing = json.dumps({"object": {"sha": "e" * 40, "type": "commit"}})
        with self.assertRaises(MODULE.BumpError) as raised:
            self.run_remote(
                [(1, ""), (0, existing)],
                lambda remote: remote.keep_reachable(MODULE.ACCESSKIT, NEW_ACCESSKIT),
            )
        self.assertEqual(raised.exception.kind, MODULE.Failure.PIN_CONFLICT)
        self.assertIn("AccessKit fork", str(raised.exception))

    def test_marker_tag_that_cannot_be_created_or_read_fails(self):
        for reply in ((1, ""), (0, "not json"), (0, "{}")):
            with self.subTest(reply=reply):
                with self.assertRaises(MODULE.BumpError) as raised:
                    self.run_remote(
                        [(1, ""), reply],
                        lambda remote: remote.keep_reachable(MODULE.ACCESSKIT, NEW_ACCESSKIT),
                    )
                self.assertEqual(raised.exception.kind, MODULE.Failure.PIN_FAILED)

    def test_branch_head_reads_the_spaceterm_branch(self):
        heads = []
        commands = self.run_remote(
            [(0, f"{HEAD_GPUI}\trefs/heads/spaceterm\n")],
            lambda remote: heads.append(remote.branch_head(MODULE.GPUI)),
        )
        self.assertEqual(commands, [["git", "ls-remote", GPUI_URL, "refs/heads/spaceterm"]])
        self.assertEqual(heads, [HEAD_GPUI])

    def test_branch_head_failures(self):
        for reply, kind in (
            ((0, ""), MODULE.Failure.BRANCH_MISSING),
            ((0, "abc\trefs/heads/spaceterm\n"), MODULE.Failure.REMOTE_FAILED),
            ((128, ""), MODULE.Failure.REMOTE_FAILED),
        ):
            with self.subTest(reply=reply):
                with self.assertRaises(MODULE.BumpError) as raised:
                    self.run_remote([reply], lambda remote: remote.branch_head(MODULE.GPUI))
                self.assertEqual(raised.exception.kind, kind)


if __name__ == "__main__":
    unittest.main()
