"""The release workflow pairs this commit with every paired published release, both ways."""

import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from spaceterm_tasks import TaskError, release_floor
from spaceterm_tasks.compatibility import (
    PROTOCOLS,
    candidate_tag,
    exercise,
    exercise_copy,
    expected,
    older_cli_state,
    plan,
    restart_into,
    still_serving,
    verdict,
)
from spaceterm_tasks.core_package import previous_majors


class FloorCore:
    """The CLI of a floor Core with the release waiting as its Pending Version.

    The Core may start the release on its own at call `silent`, as its watcher does with no
    live Terminal Session. That makes an issued confirmation stale. `busy` calls fail as a
    Core in the middle of a restart does. `lag` status reads after a confirmed restart still
    show the versions before it. `activating` status reads come from the middle of a silent
    restart, with nothing pending and the release not yet running, before it completes. Each
    command takes `duration` seconds on `clock`, or its timeout when that is shorter.
    """

    def __init__(self, silent=None, busy=(), lag=0, activating=0, clock=None, duration=0):
        self.runtime, self.pending = "1.0.0", "1.1.0"
        self.silent, self.busy, self.lag = silent, set(busy), lag
        self.activating = activating
        self.before = (self.runtime, self.pending)
        self.calls = 0
        self.restarts = 0
        self.token = None
        self.clock, self.duration = clock, duration
        self.started = []

    def __call__(self, arguments, status="ok", timeout=60.0):
        if self.clock is not None:
            self.started.append((self.clock.now, timeout))
            self.clock.now += min(self.duration, timeout)
            if self.duration > timeout:
                raise TaskError(f"the {arguments[0]} command returned no envelope")
        self.calls += 1
        if self.calls == self.silent:
            self.runtime, self.pending, self.token = self.pending, None, None
        if self.calls in self.busy:
            raise TaskError("the status command ended in core_busy")
        if arguments == ["status"] and self.activating:
            self.activating -= 1
            if not self.activating:
                self.runtime, self.pending, self.token = self.pending, None, None
            return {"data": {"runtime": {"version": "1.0.0"}, "running": True, "pending": None}}
        if arguments == ["status"]:
            runtime, pending = self.runtime, self.pending
            if self.restarts and self.lag:
                runtime, pending = self.before
                self.lag -= 1
            pending = {"version": pending} if pending else None
            return {"data": {"runtime": {"version": runtime}, "running": True, "pending": pending}}
        if arguments == ["restart"] and status == "confirmation_required":
            # With nothing pending, the preview offers a restart into the running version.
            self.token = f"c1-{self.calls}"
            target = {"from": self.runtime, "to": self.pending} if self.pending else None
            effects = {"ends_sessions": 0, "sessions": [], "pending": target}
            return {"data": {"confirmation": {"token": self.token, "effects": effects}}}
        if arguments[:2] == ["restart", "--confirm"] and arguments[2] == self.token:
            # A restart with nothing pending restarts the running version and ends its sessions.
            self.restarts += 1
            self.before = (self.runtime, self.pending)
            self.runtime, self.pending, self.token = self.pending or self.runtime, None, None
            return {"data": {}}
        raise TaskError(f"the {arguments[0]} command ended in confirmation_stale")


class Clock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class RestartIntoTests(unittest.TestCase):
    def restart(self, core, clock=None):
        clock = clock or Clock()
        return restart_into("1.1.0", core, clock=clock, sleep=clock.sleep)

    def test_a_confirmed_restart_moves_the_core_to_the_release(self):
        core = FloorCore()
        self.assertEqual(self.restart(core)["data"]["runtime"]["version"], "1.1.0")
        self.assertEqual(core.restarts, 1)

    def test_a_confirmed_restart_runs_once_while_status_still_shows_the_version_before_it(self):
        core = FloorCore(lag=2)
        self.assertEqual(self.restart(core)["data"]["runtime"]["version"], "1.1.0")
        self.assertEqual(core.restarts, 1)

    def test_a_silent_restart_before_the_preview_needs_no_confirmed_restart(self):
        core = FloorCore(silent=1)
        self.assertEqual(self.restart(core)["data"]["runtime"]["version"], "1.1.0")
        self.assertEqual(core.restarts, 0)

    def test_a_silent_restart_after_the_preview_leaves_a_stale_confirmation_and_passes(self):
        for silent, busy in ((2, ()), (2, {3}), (3, ()), (3, {4})):
            with self.subTest(silent=silent, busy=busy):
                core = FloorCore(silent=silent, busy=busy)
                self.assertEqual(self.restart(core)["data"]["runtime"]["version"], "1.1.0")
                self.assertEqual(core.restarts, 0)

    def test_a_status_during_a_silent_restart_starts_no_restart(self):
        core = FloorCore(activating=2)
        self.assertEqual(self.restart(core)["data"]["runtime"]["version"], "1.1.0")
        self.assertEqual(core.restarts, 0)

    def test_no_command_starts_or_runs_past_the_deadline(self):
        # A busy Core whose commands take 50 seconds, and one whose status and preview take
        # the full 60 seconds each, so the preview ends exactly at the deadline.
        for duration, busy in ((50, range(1, 1000)), (60, ())):
            with self.subTest(duration=duration):
                clock = Clock()
                core = FloorCore(busy=busy, clock=clock, duration=duration)
                with self.assertRaisesRegex(TaskError, "did not restart into 1.1.0"):
                    self.restart(core, clock)
                self.assertTrue(core.started)
                for started, timeout in core.started:
                    self.assertLess(started, 120)
                    self.assertLessEqual(started + timeout, 120)
                self.assertEqual(core.restarts, 0)

    def test_a_core_that_never_runs_the_release_fails_the_pair(self):
        core = FloorCore(busy=range(1, 1000))
        with self.assertRaisesRegex(TaskError, "did not restart into 1.1.0"):
            self.restart(core)


class CompatibilityPlanTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)

    def planned(self, version, published=(), majors=None):
        output = self.root / "output"
        output.write_text("")
        plan(
            output,
            version,
            published=lambda: set(published),
            work_major=lambda tag: (majors or {})[tag],
        )
        return dict(line.split("=", 1) for line in output.read_text().splitlines())

    def test_each_published_release_on_a_paired_major_pairs_with_this_commit_as_each_side(self):
        # A release published on this work major or the previous one pairs with the planned
        # release with no manual step. Older majors, releases from before the greenfield line,
        # the planned release itself on a rerun after it published, and newer releases do not.
        mine = PROTOCOLS["work"]["major"]
        published = {"0.6.8", "1.0.0", "1.1.0", "1.10.0", "1.2.0", "1.20.0", "1.30.0"}
        majors = {"v1.0.0": mine - 2, "v1.1.0": mine - 1, "v1.2.0": mine, "v1.10.0": mine}
        outputs = self.planned("1.20.0", published, majors)
        self.assertEqual(outputs["any"], "true")
        self.assertEqual(
            outputs["matrix"],
            '{"include":['
            '{"release":"v1.1.0","candidate":"client"},'
            '{"release":"v1.1.0","candidate":"core"},'
            '{"release":"v1.2.0","candidate":"client"},'
            '{"release":"v1.2.0","candidate":"core"},'
            '{"release":"v1.10.0","candidate":"client"},'
            '{"release":"v1.10.0","candidate":"core"}]}',
        )

    def test_a_published_release_whose_work_major_cannot_be_read_stops_the_plan(self):
        # Skipping that release would let the planned release publish without its pairs.
        def unreadable(tag):
            raise TaskError(f"the compatibility feed download step failed for {tag}")

        output = self.root / "output"
        output.write_text("")
        with self.assertRaisesRegex(TaskError, "feed download"):
            plan(output, "1.3.0", published=lambda: {"1.2.0"}, work_major=unreadable)
        self.assertEqual(output.read_text(), "")

    def test_a_release_with_no_paired_release_plans_no_pair(self):
        self.assertEqual(self.planned("0.11.0"), {"matrix": '{"include":[]}', "any": "false"})

    def test_the_plan_needs_a_major_minor_patch_version(self):
        for version in ("1.3", "v1.3.0"):
            with self.subTest(version=version), self.assertRaises(TaskError):
                self.planned(version)

    def test_the_candidate_is_tagged_one_minor_past_the_newest_published_release(self):
        self.assertEqual(candidate_tag(lambda: {"0.6.8", "1.2.0", "2.0.3", "1.10.0"}), "v2.1.0")
        with self.assertRaises(TaskError):
            candidate_tag(lambda: {"0.6.8"})

    def test_this_cli_works_one_major_back_and_that_releases_cli_is_refused_as_older(self):
        def protocols(work, service):
            return {"work": {"major": work, "minor": 0}, "service": {"major": service, "minor": 4}}

        current = protocols(3, 2)
        previous = {"work": 2, "service": 1}
        works = {"list": "ok", "status": "ok"}
        for release in (protocols(3, 2), protocols(2, 2), protocols(3, 1), protocols(2, 1)):
            with self.subTest(release=release):
                self.assertEqual(expected("client", release, current, previous), works)
        self.assertEqual(expected("core", protocols(3, 2), current, previous), works)
        self.assertEqual(
            expected("core", protocols(2, 2), current, previous),
            {"list": "cli_too_old", "status": "ok"},
        )
        self.assertEqual(
            expected("core", protocols(3, 1), current, previous),
            {"list": "ok", "status": "cli_too_old"},
        )
        for release in (protocols(1, 2), protocols(4, 2), protocols(3, 0), protocols(3, 3)):
            for candidate in ("client", "core"):
                with self.subTest(candidate=candidate, release=release):
                    with self.assertRaises(TaskError):
                        expected(candidate, release, current, previous)

    def test_a_client_that_keeps_no_previous_major_names_that_releases_core_as_older(self):
        def protocols(work, service):
            return {"work": {"major": work, "minor": 0}, "service": {"major": service, "minor": 4}}

        # Work 2 keeps no work 1 code (ADR 0067), while the service lane keeps its window.
        current = protocols(2, 2)
        previous = {"work": None, "service": 1}
        self.assertEqual(
            expected("client", protocols(1, 1), current, previous),
            {"list": "core_too_old", "status": "ok"},
        )
        self.assertEqual(
            expected("core", protocols(1, 1), current, previous),
            {"list": "cli_too_old", "status": "cli_too_old"},
        )
        self.assertEqual(
            expected("client", protocols(2, 2), current, previous),
            {"list": "ok", "status": "ok"},
        )

    def test_that_releases_cli_refuses_this_commits_newer_cli_state_before_either_protocol(self):
        def protocols(work, service):
            return {"work": {"major": work, "minor": 0}, "service": {"major": service, "minor": 4}}

        current = protocols(2, 2)
        previous = {"work": None, "service": 1}
        refused = {"list": "incompatible_state", "status": "incompatible_state"}
        for release in (protocols(1, 1), protocols(2, 2)):
            with self.subTest(release=release):
                self.assertEqual(
                    expected("core", release, current, previous, older_state=True), refused
                )
        # This commit's CLI migrates the older state itself, so its pairs keep the protocol rule.
        self.assertEqual(
            expected("client", protocols(1, 1), current, previous, older_state=True),
            {"list": "core_too_old", "status": "ok"},
        )
        # The protocol window still applies first.
        with self.assertRaises(TaskError):
            expected("core", protocols(3, 2), current, previous, older_state=True)

    def test_cp_follows_the_work_version_the_pair_selects_when_its_cli_has_cp(self):
        def protocols(major, minor):
            return {"work": {"major": major, "minor": minor}, "service": {"major": 2, "minor": 4}}

        previous = {"work": None, "service": 1}
        works = {"list": "ok", "status": "ok"}
        cases = [
            # This commit's CLI has cp, and only a Core at work 3.2 or later carries Transfers.
            ("client", (3, 2), (3, 2), {**works, "cp": "ok"}),
            ("client", (3, 2), (3, 1), {**works, "cp": "unsupported"}),
            ("client", (3, 2), (3, 0), {**works, "cp": "unsupported"}),
            ("client", (3, 3), (3, 2), {**works, "cp": "ok"}),
            # That release's CLI has cp only from work 3.2.
            ("core", (3, 2), (3, 2), {**works, "cp": "ok"}),
            ("core", (3, 3), (3, 2), {**works, "cp": "ok"}),
            ("core", (3, 2), (3, 1), works),
            # A build before Transfers has no cp to run.
            ("client", (3, 1), (3, 1), works),
            ("client", (3, 1), (3, 0), works),
        ]
        for candidate, mine, theirs, outcome in cases:
            with self.subTest(candidate=candidate, mine=mine, theirs=theirs):
                self.assertEqual(
                    expected(candidate, protocols(*theirs), protocols(*mine), previous), outcome
                )
        # A work 4 CLI that keeps work 3 selects the release's work 3 minor.
        for theirs, copy in (((3, 2), "ok"), ((3, 1), "unsupported")):
            with self.subTest(theirs=theirs):
                self.assertEqual(
                    expected(
                        "client", protocols(*theirs), protocols(4, 0), {**previous, "work": 3}
                    ),
                    {**works, "cp": copy},
                )
        # Without a working work admission, or with refused CLI state, cp never runs.
        self.assertEqual(
            expected("client", protocols(2, 9), protocols(3, 2), previous),
            {"list": "core_too_old", "status": "ok"},
        )
        self.assertEqual(
            expected("core", protocols(3, 2), protocols(3, 2), previous, older_state=True),
            {"list": "incompatible_state", "status": "incompatible_state"},
        )

    def test_a_release_writes_older_cli_state_only_below_this_commits_generation(self):
        def source(cli_state):
            return "".join(
                f"pub const {name}: Generations = Generations {{ oldest: 1, current: {value} }};\n"
                for name, value in (
                    ("CORE_DATA", 3),
                    ("CLI_STATE", cli_state),
                    ("DESKTOP_CONFIG", 3),
                    ("DESKTOP_STATE", 3),
                )
            )

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            declared = root / release_floor.SOURCE
            declared.parent.mkdir(parents=True)
            declared.write_text(source(2))
            for released, older in ((1, True), (2, False)):
                generations = release_floor.generations(source(released))
                with self.subTest(released=released):
                    with patch.object(release_floor, "released", return_value=generations):
                        self.assertEqual(older_cli_state("v0.13.1", root), older)
            with patch.object(release_floor, "released", return_value=None):
                with self.assertRaises(TaskError):
                    older_cli_state("v0.13.1", root)

    def test_the_source_tree_declares_which_previous_majors_its_client_speaks(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "crates/spaceterm-protocol/src/version.rs"
            source.parent.mkdir(parents=True)
            source.write_text(
                "pub const PREVIOUS_WORK: Option<ProtocolVersion> = None;\n"
                "pub const PREVIOUS_SERVICE: Option<ProtocolVersion> =\n"
                "    Some(ProtocolVersion { major: 1, minor: 4 });\n"
                "pub const PREVIOUS_DESKTOP_CHANNEL: Option<ProtocolVersion> = None;\n"
            )
            self.assertEqual(
                previous_majors(root),
                {"work": None, "service": 1, "desktop_channel": None},
            )
            source.write_text("pub const PREVIOUS_WORK: Option<ProtocolVersion> = None;\n")
            with self.assertRaises(TaskError):
                previous_majors(root)

    def test_planned_pairs_must_all_pass_and_skipped_pairs_pass_only_without_any(self):
        verdict("success", "true", "success")
        verdict("success", "false", "skipped")
        for planning, planned, pairs in [
            ("success", "true", "skipped"),
            ("success", "true", "failure"),
            ("success", "true", "cancelled"),
            ("success", "false", "success"),
            ("success", "", "skipped"),
            ("failure", "false", "skipped"),
            ("failure", "true", "success"),
        ]:
            with self.subTest(planning=planning, planned=planned, pairs=pairs):
                with self.assertRaises(TaskError):
                    verdict(planning, planned, pairs)


class PaneCompatibilityTests(unittest.TestCase):
    def test_a_compatible_pair_must_finish_a_command_and_read_its_output(self):
        marker = "spaceterm-compatibility-output"
        # The output shapes of the CLI JSON contract: a short run stays on the screen, and a
        # longer one scrolls its first lines into the history rows.
        for output in [
            {"rows": [], "screen": {"rows": [f"$ printf '{marker}\\n'", marker, "$", ""]}},
            {"rows": [{"row": 0, "text": marker, "wrapped": False}], "screen": {"rows": ["$"]}},
        ]:
            calls = []

            def cli(client, arguments, environment, output=output):
                calls.append(arguments)
                if arguments[:2] == ["pane", "run"]:
                    return {
                        "data": {"run": {"state": "finished", "exit_status": 0}, "output": output}
                    }
                return {"data": {}}

            with (
                self.subTest(output=output),
                patch("spaceterm_tasks.compatibility._outcome", return_value="ok"),
                patch("spaceterm_tasks.compatibility._envelope", side_effect=cli),
            ):
                exercise("client", {}, {"list": "ok", "status": "ok"})
                self.assertEqual(
                    [call[:2] for call in calls],
                    [["workspace", "create"], ["pane", "run"], ["pane", "read"]],
                )

    def test_a_pair_fails_if_the_run_receipt_is_unreadable_or_output_is_lost(self):
        for reply in [
            {"run": {"state": "unconfirmed", "exit_status": None}},
            {
                "run": {"state": "finished", "exit_status": 0},
                "output": {
                    "rows": [],
                    "screen": {"rows": ["$ printf 'spaceterm-compatibility-output\\n'", "$"]},
                },
            },
            {"run": {"state": "finished", "exit_status": 0}},
        ]:

            def cli(client, arguments, environment):
                return {"data": reply if arguments[:2] == ["pane", "run"] else {}}

            with (
                self.subTest(reply=reply),
                patch("spaceterm_tasks.compatibility._outcome", return_value="ok"),
                patch("spaceterm_tasks.compatibility._envelope", side_effect=cli),
                self.assertRaises(TaskError),
            ):
                exercise("client", {}, {"list": "ok", "status": "ok"})

    def test_after_a_state_refusal_the_core_keeps_serving_this_commits_cli(self):
        class Core:
            def __init__(self, exited=False):
                self.exited = exited

            def poll(self):
                return 1 if self.exited else None

        live = {"status": "ok", "data": {"terminal_counters": {"sessions": 0}}}
        # An offline read is ok but carries no counters, so it proves no live lane.
        offline = {"status": "ok", "data": {"terminal_counters": None}}
        with (
            patch(
                "spaceterm_tasks.compatibility._envelope",
                side_effect=[TaskError("busy"), offline, live],
            ) as envelope,
            patch("spaceterm_tasks.compatibility.time.sleep"),
        ):
            still_serving("client", {}, Core())
        self.assertEqual(envelope.call_count, 3)
        with patch("spaceterm_tasks.compatibility._envelope", return_value=offline):
            with self.assertRaises(TaskError):
                still_serving("client", {}, Core(exited=True))
        with patch("spaceterm_tasks.compatibility._envelope", return_value=live):
            with self.assertRaises(TaskError):
                still_serving("client", {}, Core(exited=True))
        with (
            patch("spaceterm_tasks.compatibility._envelope", return_value=offline),
            patch("spaceterm_tasks.compatibility.time.sleep"),
            patch("spaceterm_tasks.compatibility.time.monotonic", side_effect=[0, 1, 100]),
        ):
            with self.assertRaises(TaskError):
                still_serving("client", {}, Core())

    def test_an_incompatible_work_peer_is_not_sent_pane_commands(self):
        with (
            patch("spaceterm_tasks.compatibility._outcome", side_effect=["cli_too_old", "ok"]),
            patch("spaceterm_tasks.compatibility._envelope") as envelope,
        ):
            exercise("client", {}, {"list": "cli_too_old", "status": "ok"})
        envelope.assert_not_called()


class CopyCompatibilityTests(unittest.TestCase):
    """`cp` against the Core on the same host, so a Machine path is a local one."""

    def copying(self, change=lambda data, download: data):
        """A CLI whose `cp` copies on this host through `change`, and whose other commands
        succeed. Returns it and the `cp` arguments it saw."""
        copies = []

        def cli(client, arguments, environment):
            if arguments[:2] == ["pane", "run"]:
                marker = "spaceterm-compatibility-output"
                output = {"rows": [], "screen": {"rows": [marker]}}
                return {"data": {"run": {"state": "finished", "exit_status": 0}, "output": output}}
            if arguments[0] == "cp":
                copies.append(arguments[1:])
                source, destination = (Path(path.removeprefix(":")) for path in arguments[1:])
                data = change(source.read_bytes(), arguments[1].startswith(":"))
                Path(destination).write_bytes(data)
            return {"data": {}}

        return cli, copies

    def test_a_pair_with_transfers_copies_a_file_to_the_core_and_back_unchanged(self):
        cli, copies = self.copying()
        with (
            patch("spaceterm_tasks.compatibility._outcome", return_value="ok"),
            patch("spaceterm_tasks.compatibility._envelope", side_effect=cli),
        ):
            exercise("client", {}, {"list": "ok", "status": "ok", "cp": "ok"})
        (upload_source, upload_destination), (download_source, download_destination) = copies
        self.assertFalse(upload_source.startswith(":"))
        self.assertTrue(upload_destination.startswith(":/"))
        self.assertEqual(download_source, upload_destination)
        self.assertFalse(download_destination.startswith(":"))

    def test_a_copy_that_changes_or_loses_the_file_fails_the_pair(self):
        def lose(client, arguments, environment):
            return {"data": {}}

        changed, _ = self.copying(lambda data, download: data[:-1] + b"x" if download else data)
        truncated, _ = self.copying(lambda data, download: data[:-1])
        for cli in (changed, truncated, lose):
            with (
                self.subTest(cli=cli),
                patch("spaceterm_tasks.compatibility._envelope", side_effect=cli),
                self.assertRaises(TaskError),
            ):
                exercise_copy("client", {}, "ok")

    def test_a_pair_without_transfers_must_refuse_cp_as_unsupported_with_exit_5(self):
        with (
            patch("spaceterm_tasks.compatibility._result", return_value=("unsupported", 5)) as run,
            patch("spaceterm_tasks.compatibility._envelope") as envelope,
        ):
            exercise_copy("client", {}, "unsupported")
        self.assertEqual(run.call_args.args[1][0], "cp")
        envelope.assert_not_called()
        for result in (("unsupported", 1), ("ok", 0), ("not_found", 4), ("timed out", None)):
            with (
                self.subTest(result=result),
                patch("spaceterm_tasks.compatibility._result", return_value=result),
                self.assertRaises(TaskError),
            ):
                exercise_copy("client", {}, "unsupported")

    def test_a_refusing_cli_must_copy_nothing(self):
        def refuse_after_copying(client, arguments, environment):
            source, destination = (Path(path.removeprefix(":")) for path in arguments[1:])
            shutil.copyfile(source, destination)
            return ("unsupported", 5)

        with (
            patch("spaceterm_tasks.compatibility._result", side_effect=refuse_after_copying),
            self.assertRaises(TaskError),
        ):
            exercise_copy("client", {}, "unsupported")

    def test_a_pair_that_expects_no_cp_runs_none(self):
        cli, copies = self.copying()
        with (
            patch("spaceterm_tasks.compatibility._outcome", return_value="ok"),
            patch("spaceterm_tasks.compatibility._envelope", side_effect=cli),
            patch("spaceterm_tasks.compatibility._result") as run,
        ):
            exercise("client", {}, {"list": "ok", "status": "ok"})
        self.assertEqual(copies, [])
        run.assert_not_called()
