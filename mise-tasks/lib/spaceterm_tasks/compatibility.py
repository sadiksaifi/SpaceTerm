"""Pair this commit with published SpaceTerm releases across the protocol and the update path.

The plan pairs this commit with every published release that ADR 0035 says it must still
talk to, read from GitHub at planning time. For each one, the release workflow runs two pairs
on x86_64 Linux: this commit's CLI against that release's Core, and that release's CLI
against this commit's Core.

The release workflow also runs the update-from-floor pair: the Core of the release's Update
Floor, with Workspace organization and a pairing, updates to the release's own signed Core
archive and restarts into it. ADR 0064 owns the floor.
"""

import json
import os
import pty
import re
import select
import shutil
import signal
import subprocess
import tempfile
import time
import tomllib
from contextlib import contextmanager
from pathlib import Path, PurePosixPath

from spaceterm_tasks import ROOT, TaskError, release_feed, release_floor, update_signing
from spaceterm_tasks.bounded_tar import open_archive
from spaceterm_tasks.cargo import build_executable
from spaceterm_tasks.core_package import (
    MAX_EXPANDED,
    MAX_MEMBERS,
    PREVIOUS_MAJORS,
    PROTOCOLS,
    SHARED_RESOURCES,
    TARGETS,
    artifact_trust,
    compile_terminfo,
    core_floor,
)
from spaceterm_tasks.packaging import RELEASE_FLOOR, SHELL_INTEGRATION, packaged_environment

TARGET = TARGETS["linux"]
# Each side of a pair is this commit or the paired release.
SIDES = ("client", "core")
STARTUP = 60
COMMAND = 60


def _release_pattern():
    """cliff.toml's tag_pattern, which decides what a release is."""
    with open(ROOT / "cliff.toml", "rb") as config:
        return re.compile(tomllib.load(config)["git"]["tag_pattern"])


def _published_tags(published):
    """The published release tags that cliff.toml's tag_pattern admits, oldest first."""
    pattern = _release_pattern()
    return sorted(
        (tag for tag in (f"v{release}" for release in published()) if pattern.match(tag)),
        key=_order,
    )


def matrix(paired):
    """The workflow's pair jobs: each paired release, once with this commit as each side."""
    return [{"release": tag, "candidate": side} for tag in paired for side in SIDES]


def published_work_major(tag):
    """The work protocol major of published release `tag`, from its signed Linux Core feed."""
    name = release_feed.feed_name("core", "linux-x86_64")
    with tempfile.TemporaryDirectory(prefix="spaceterm-compatibility-") as temporary:
        download = Path(temporary)
        _checked(
            [
                "gh",
                "release",
                "download",
                tag,
                "--pattern",
                name,
                "--pattern",
                f"{name}.sig",
                "--dir",
                str(download),
            ],
            "feed download",
        )
        feed, signature = download / name, download / f"{name}.sig"
        update_signing.verify(artifact_trust("spaceterm"), feed, signature)
        document = release_feed.check(feed.read_bytes(), "core", "linux-x86_64")
    if document["version"] != tag[1:]:
        raise TaskError(f"the Core feed of {tag} names another release")
    return document["protocols"]["work"]["major"]


def paired(
    version,
    *,
    published=release_floor.published_releases,
    work_major=published_work_major,
    current=PROTOCOLS,
):
    """The published releases older than `version` that ADR 0035 pairs with it, oldest first:
    those whose work major is this commit's or the previous one."""
    mine = current["work"]["major"]
    return [
        tag
        for tag in _published_tags(published)
        if _order(tag) < _order(f"v{version}") and work_major(tag) in (mine, mine - 1)
    ]


def plan(
    output,
    version,
    *,
    published=release_floor.published_releases,
    work_major=published_work_major,
):
    """Write the matrix and whether it has any job as GitHub step outputs.

    Release `version` publishes only after every pair passes. A rerun after `version` itself
    was published plans the same pairs, because only older releases pair with it.
    """
    if not release_feed.VERSION.fullmatch(version):
        raise TaskError("the compatibility plan needs the MAJOR.MINOR.PATCH release version")
    include = matrix(paired(version, published=published, work_major=work_major))
    with open(output, "a") as outputs:
        outputs.write(f"matrix={json.dumps({'include': include}, separators=(',', ':'))}\n")
        outputs.write(f"any={'true' if include else 'false'}\n")
    print(f"{len(include)} compatibility pairs planned.")


def verdict(planning, planned, pairs):
    """Passes only when planning succeeded and the pairs ran as planned: every one passed when
    the plan had any, and none ran when it had none. The arguments are GitHub job results and
    the plan's `any` output."""
    if planning != "success":
        raise TaskError("the compatibility plan did not succeed")
    if (planned, pairs) not in (("true", "success"), ("false", "skipped")):
        raise TaskError(f"the planned pairs ended {pairs}")
    print("Every planned compatibility pair passed.")


def candidate_tag(published=release_floor.published_releases):
    """A release tag for this commit's build: the next minor after the newest published release."""
    tags = _published_tags(published)
    if not tags:
        raise TaskError("a candidate pairs with a published release")
    major, minor, _ = _order(tags[-1])
    return f"v{major}.{minor + 1}.0"


# Each command admits on one protocol: `list` on the work protocol, `status` on the service lane.
LANES = {"list": "work", "status": "service"}
# The work version that added Transfers, which `cp` uses, under ADR 0070.
TRANSFERS = (3, 2)
# A small file with every byte value, so a copy that alters any byte fails.
COPY_PAYLOAD = bytes(range(256)) * 64


def expected(candidate, release, current=PROTOCOLS, previous=PREVIOUS_MAJORS, *, older_state=False):
    """The outcome ADR 0035 allows each command of a pair, from both builds' `protocols` and
    the previous majors this commit's client speaks.

    A client speaks its major and usually the previous one, and a Core speaks one, so this
    commit's CLI works with a Core one major behind, while that release's CLI is refused as too
    old. Work 2 keeps no work 1 code (ADR 0067), so a work 1 Core refuses this commit's CLI as
    the older side. An outcome is `ok`, or `cli_too_old` or `core_too_old` for an
    `incompatible_protocol` refusal that names that side as the older one.

    `older_state` says the release writes an older CLI state generation than this commit. This
    commit's Core migrates the CLI state of the pair's one account at startup, so that
    release's CLI refuses it as `incompatible_state` before either protocol.

    A pair whose work admission works also expects `cp` when the pair's CLI speaks work 3.2 or
    later, since an older CLI has no `cp`. It is `ok` when the work version the two select
    carries Transfers, and `unsupported` when it does not.
    """
    allowed = {}
    for command, lane in LANES.items():
        mine, theirs = current[lane]["major"], release[lane]["major"]
        if theirs not in (mine, mine - 1):
            raise TaskError(f"a paired release's {lane} major is this commit's or the previous one")
        if theirs == mine:
            allowed[command] = "ok"
        elif candidate == "client":
            allowed[command] = "ok" if previous[lane] == theirs else "core_too_old"
        else:
            allowed[command] = "cli_too_old"
    if candidate == "core" and older_state:
        return dict.fromkeys(LANES, "incompatible_state")
    cli = current if candidate == "client" else release
    if allowed["list"] == "ok" and _work(cli) >= TRANSFERS:
        selected = min(_work(current), _work(release))
        allowed["cp"] = "ok" if selected >= TRANSFERS else "unsupported"
    return allowed


def _work(protocols):
    return (protocols["work"]["major"], protocols["work"]["minor"])


def older_cli_state(tag, root=ROOT):
    """Whether published release `tag` writes an older CLI state generation than this commit."""
    released = release_floor.released(tag[1:], root)
    if released is None:
        raise TaskError("a paired release declares its Data Generations")
    try:
        mine = release_floor.generations((Path(root) / release_floor.SOURCE).read_text())
    except OSError:
        raise TaskError("the Data Generation source is unavailable") from None
    return released["CLI_STATE"][1] < mine["CLI_STATE"][1]


def pair(tag, candidate, *, release_tag=None):
    """Run one pair: `candidate` names the side this commit plays against published release
    `tag`. `expected` refuses a release outside the protocol window of ADR 0035."""
    if not _release_pattern().match(tag) or candidate not in SIDES:
        raise TaskError("a pair names a stable release tag and a candidate side")
    with tempfile.TemporaryDirectory(prefix="spaceterm-compatibility-") as temporary:
        directory = Path(temporary)
        published, protocols = fetch(tag, directory / "release")
        older_state = candidate == "core" and older_cli_state(tag)
        allowed = expected(candidate, protocols, older_state=older_state)
        built = build_candidate(release_tag or candidate_tag(), directory / "candidate")
        environment = _environment(directory / "account")
        if candidate == "client":
            install(published, environment, "off")
            exercise(built, environment, allowed)
        else:
            set_up_account(environment)
            with _serving(built, environment, directory / "core.log") as core:
                exercise(published / "bin/spaceterm", environment, allowed, core)
                if older_state:
                    still_serving(built, environment, core)
    print(f"This commit's {candidate} and {tag} behave as ADR 0035 requires.")


def build_candidate(tag, destination):
    """This commit's executable as a SpaceTerm release, in the installed Linux layout.

    build.rs gives the release identity only to a build of an annotated tag at HEAD, so this
    uses its planned tag, or creates and removes a local tag for a manual pair.
    """
    exists = (
        subprocess.run(
            ["git", "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}"],
            cwd=ROOT,
            capture_output=True,
        ).returncode
        == 0
    )
    identity = ["-c", "user.name=SpaceTerm compatibility", "-c", "user.email=compatibility@invalid"]
    if not exists:
        _checked(["git", *identity, "tag", "-a", tag, "-m", "Compatibility candidate"], "tag")
    try:
        executable = build_executable(
            "--release",
            "--locked",
            "--package",
            "spaceterm-cli",
            "--no-default-features",
            binary="spaceterm",
            env={**packaged_environment(tag), RELEASE_FLOOR: core_floor(tag)},
        )
    finally:
        if not exists:
            _checked(["git", "tag", "-d", tag], "untag")
    binary = destination / "bin/spaceterm"
    binary.parent.mkdir(parents=True)
    shutil.copyfile(executable, binary)
    binary.chmod(0o755)
    resources = destination / SHARED_RESOURCES
    shutil.copytree(SHELL_INTEGRATION, resources / "shell-integration")
    compile_terminfo(resources / "terminfo", TARGET)
    return binary


def fetch(tag, destination):
    """Release `tag`'s authenticated Linux Core archive, unpacked as the installer stages it,
    and its protocol versions."""
    name = release_feed.archive_name("core", tag[1:], "linux-x86_64")
    destination.mkdir()
    download = destination / "download"
    _checked(
        [
            "gh",
            "release",
            "download",
            tag,
            "--pattern",
            name,
            "--pattern",
            f"{name}.sig",
            "--dir",
            str(download),
        ],
        "download",
    )
    archive, signature = download / name, download / f"{name}.sig"
    update_signing.verify(artifact_trust("spaceterm"), archive, signature)
    with open_archive(archive, maximum=MAX_EXPANDED, members=MAX_MEMBERS) as source:
        members = [
            member
            for member in source
            if PurePosixPath(member.name).parts[:1] == ("core",)
            and (member.isfile() or member.isdir())
        ]
        source.extractall(destination, members=members, filter="data")
    try:
        build = json.loads((destination / "core/build.json").read_bytes())
    except (OSError, json.JSONDecodeError):
        raise TaskError("the release archive has no build document") from None
    found = tuple(build.get(key) for key in ("identity", "version", "target"))
    if found != ("spaceterm", tag[1:], TARGET):
        raise TaskError("the release archive is not that release's Linux Core")
    protocols = build.get("protocols")
    if not isinstance(protocols, dict) or not all(
        isinstance((protocols.get(lane) or {}).get(part), int)
        for lane in LANES.values()
        for part in ("major", "minor")
    ):
        raise TaskError("the release archive names no protocol versions")
    tree = destination / "core"
    shutil.copyfile(archive, tree / "artifact.tar.gz")
    shutil.copyfile(signature, tree / "artifact.sig")
    return tree, protocols


def install(tree, environment, network):
    """Install and start a release Core through its own installer steps: retain, then setup.

    Setup starts the Core as a systemd user service, which needs boot startup already
    authorized for the account. `network` is setup's `--network` value. Without one, setup needs
    a person at a terminal, and this harness has none, so setup refuses with
    `interaction_required`.
    """
    _checked([str(tree / "bin/spaceterm"), "internal", "retain", str(tree)], "retain", environment)
    setup = ["setup", "--network", network]
    if (outcome := _outcome(LAUNCHER, setup, environment)) != "ok":
        raise TaskError(f"the release Core's setup failed ({outcome})")


def set_up_account(environment):
    """Create the account state this commit's foreground Core needs, as its setup would."""
    example = build_executable(
        "--locked", "--package", "spaceterm-cli", binary="account_setup", example=True
    )
    _checked([str(example), "spaceterm"], "account setup", environment)


def exercise(client, environment, allowed, core=None):
    """Require each of `client`'s commands to end in the outcome `allowed` names for it.

    `list` admits on the work protocol and `status` on the service lane, so each negotiates its
    own version. `list` is retried while the Core starts; `core` is its process when this pair
    started it. `cp` runs when `allowed` expects it.
    """
    deadline = time.monotonic() + STARTUP
    while (outcome := _outcome(client, ["list"], environment)) != allowed["list"]:
        if (core is not None and core.poll() is not None) or time.monotonic() >= deadline:
            raise TaskError(f"the client's list ended in {outcome}")
        time.sleep(0.25)
    if (outcome := _outcome(client, ["status"], environment)) != allowed["status"]:
        raise TaskError(f"the client's status ended in {outcome}")
    if allowed["list"] == "ok":
        exercise_terminal(client, environment)
    if "cp" in allowed:
        exercise_copy(client, environment, allowed["cp"])


def exercise_copy(client, environment, allowed):
    """Copy a small file to the Core and back with `client`'s `cp` when `allowed` is `ok`, and
    require both copies to keep its bytes. When it is `unsupported`, require `cp` to refuse as
    `unsupported` with exit 5 and copy nothing.

    Both sides of a pair run on one host as one account, so a Machine path is also a local one.
    """
    with tempfile.TemporaryDirectory(prefix="spaceterm-compatibility-copy-") as temporary:
        directory = Path(temporary)
        source, uploaded, downloaded = (
            directory / name for name in ("source.bin", "uploaded.bin", "downloaded.bin")
        )
        source.write_bytes(COPY_PAYLOAD)
        upload = ["cp", str(source), f":{uploaded}"]
        if allowed == "unsupported":
            if _result(client, upload, environment) != ("unsupported", 5) or uploaded.exists():
                raise TaskError("cp did not refuse a Core without Transfers as unsupported")
            return
        _envelope(client, upload, environment)
        _envelope(client, ["cp", f":{uploaded}", str(downloaded)], environment)
        for copy in (uploaded, downloaded):
            if not copy.is_file() or copy.read_bytes() != COPY_PAYLOAD:
                raise TaskError("cp did not keep the file's bytes")


def still_serving(client, environment, core):
    """Require this commit's Core, after that release's CLI refused the CLI state it migrated,
    to keep running and admit this commit's `client` on the service lane.

    `status` falls back to an offline read when the lane does not answer, so only Terminal
    Diagnostics counters, which a live lane alone reports, prove the Core answered.
    """
    deadline = time.monotonic() + STARTUP
    while True:
        try:
            data = _envelope(client, ["status"], environment).get("data") or {}
        except TaskError:
            data = {}
        if data.get("terminal_counters") is not None and core.poll() is None:
            return
        if core.poll() is not None or time.monotonic() >= deadline:
            raise TaskError("this commit's Core did not admit this commit's status on its lane")
        time.sleep(0.25)


def exercise_terminal(client, environment):
    """Exercise work admission, input, progress, run completion and screen decoding with the
    paired executable, rather than letting list/status stand in for the Pane protocol.
    """
    workspace = f"protocol-compatibility-{os.getpid()}"
    _envelope(client, ["workspace", "create", workspace], environment)
    marker = "spaceterm-compatibility-output"
    finished = _envelope(
        client, ["pane", "run", f"printf '{marker}\\n'", "--workspace", workspace], environment
    )
    run = finished["data"].get("run") or {}
    if run.get("state") != "finished" or run.get("exit_status") != 0:
        raise TaskError("the compatibility command returned no successful run receipt")
    # The screen also shows the typed command, which contains the marker, so only a line of
    # its own proves the output.
    if marker not in (text.strip() for text in output_text(finished["data"].get("output") or {})):
        raise TaskError("the compatibility command lost its output")
    _envelope(client, ["pane", "read", "--workspace", workspace], environment)


def output_text(output):
    """Each line of a `pane run` output in the CLI JSON contract: the history rows, objects
    with `text`, then the screen rows, strings. Output that never scrolled has no history rows.
    """
    for row in output.get("rows") or []:
        yield row.get("text", "")
    yield from (output.get("screen") or {}).get("rows") or []


# The Command Line Tool that setup links for the release identity.
LAUNCHER = Path.home() / ".local/bin/spaceterm"
WORKSPACE = "update-from-floor"
SAVED_MACHINE = "floor"
RESTART = 120


def update(tag, archive, signature):
    """Update the Core of release `tag`'s Update Floor to `archive`, that release's signed Linux
    Core, as a person on the floor release would, and require their work to survive.

    The floor Core gets a Workspace and a pairing with this account's own CLI. It installs the
    archive, restarts into it, and must then report the release's version in `status`, list the
    Workspace, and answer over the pairing. A release that is its own floor has no release to
    update from, so the pair passes without running.
    """
    version = tag[1:]
    floor = release_floor.floor("core", version)
    if floor == version:
        print(f"{tag} is its own Update Floor; no published release updates to it.")
        return
    with tempfile.TemporaryDirectory(prefix="spaceterm-update-pair-") as temporary:
        directory = Path(temporary)
        published, _ = fetch(f"v{floor}", directory / "floor")
        environment = _environment(directory / "account")
        install(published, environment, "127.0.0.1")
        _envelope(LAUNCHER, ["workspace", "create", WORKSPACE], environment)
        pair_with_self(environment)
        updated = _envelope(
            LAUNCHER,
            ["update", "--archive", str(archive), "--signature", str(signature)],
            environment,
        )
        # The Core may already have started the release on its own.
        installed = (updated["data"].get("pending") or {}).get("version")
        if version not in (installed, updated["data"].get("running")):
            raise TaskError(f"the floor release {floor} did not install {tag}")
        restart_into(
            version,
            lambda arguments, status="ok", timeout=COMMAND: _envelope(
                LAUNCHER, arguments, environment, status, timeout
            ),
        )
        for arguments in (["list"], ["list", "--machine", SAVED_MACHINE]):
            listed = _envelope(LAUNCHER, arguments, environment)
            names = [workspace["ref"]["label"] for workspace in listed["data"]["workspaces"]]
            if WORKSPACE not in names:
                raise TaskError(f"the Workspace did not survive the update to {tag}")
    print(f"The Core of {floor} updated to {tag} with its Workspace and pairing intact.")


def restart_into(version, cli, deadline=RESTART, *, clock=time.monotonic, sleep=time.sleep):
    """Bring SpaceTerm Core onto `version`, its Pending Version, and return its status.

    With no live Terminal Session, the Core's update engine may restart into a nonbreaking
    Pending Version on its own at any moment under ADR 0034, which makes an issued confirmation
    stale. So this reads `status`, previews a restart only while `version` still waits and no
    confirmed restart has run, confirms it only when the preview still moves to `version`, and
    repeats until the Core runs `version`. Either transition passes, and the verdict depends
    only on where the Core ends. No command starts after the deadline, and each one's timeout
    ends by it. `cli(arguments, status, timeout)` returns the CLI's envelope or raises
    TaskError.
    """
    end = clock() + deadline

    def run(arguments, status="ok"):
        remaining = end - clock()
        if remaining <= 0:
            raise TaskError(f"SpaceTerm Core did not restart into {version}")
        return cli(arguments, status, min(remaining, COMMAND))

    restarted = False
    while True:
        try:
            status = run(["status"])
            data = status["data"]
            if data["runtime"]["version"] == version and data["running"]:
                return status
            if not restarted and (data.get("pending") or {}).get("version") == version:
                confirmation = run(["restart"], "confirmation_required")["data"]["confirmation"]
                # The Core may have started the release since `status`, leaving a preview that
                # would restart it again.
                if (confirmation["effects"].get("pending") or {}).get("to") == version:
                    run(["restart", "--confirm", confirmation["token"]])
                    restarted = True
        except TaskError:
            pass
        if clock() >= end:
            raise TaskError(f"SpaceTerm Core did not restart into {version}")
        sleep(1)


def pair_with_self(environment, timeout=60):
    """Pair this account's CLI with its own Core over Network Access, as another device would.

    `pair` needs a terminal, so it runs on a pseudo-terminal. `machine add` reads the
    Invitation Link from a pipe and reports the Comparison Code as a JSON event.
    """
    deadline = time.monotonic() + timeout
    primary, secondary = pty.openpty()
    inviting = subprocess.Popen(
        [str(LAUNCHER), "pair"],
        stdin=secondary,
        stdout=secondary,
        stderr=secondary,
        env=environment,
        start_new_session=True,
    )
    os.close(secondary)
    joining = None
    try:
        link = _read_until(
            primary, re.compile(rb"spaceterm://pair/[^\s\x1b]+(?=[\s\x1b])"), deadline
        ).group(0)
        joining = subprocess.Popen(
            [str(LAUNCHER), "--json", "machine", "add", SAVED_MACHINE, "--trust"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env=environment,
        )
        stdin, stdout = joining.stdin, joining.stdout
        if stdin is None or stdout is None:
            raise TaskError("machine add has no pipes")
        stdin.write(link + b"\n")
        stdin.close()
        event = json.loads(stdout.readline())
        if event.get("event") != "comparison_code":
            raise TaskError("machine add reported no Comparison Code")
        _confirm_pairing(primary, event["data"]["code"].encode(), deadline)
        lines = stdout.read().splitlines()
        added = json.loads(lines[-1] if lines else b"{}")
        if joining.wait(timeout=max(deadline - time.monotonic(), 1)) or added.get("status") != "ok":
            raise TaskError("machine add did not pair with the floor Core")
        if inviting.wait(timeout=max(deadline - time.monotonic(), 1)):
            raise TaskError("pair did not approve the device")
    except (subprocess.TimeoutExpired, json.JSONDecodeError, KeyError, AttributeError):
        raise TaskError("pairing with the floor Core did not finish") from None
    finally:
        for process in (inviting, joining):
            if process is not None and process.poll() is None:
                process.kill()
                process.wait()
        os.close(primary)


def _confirm_pairing(descriptor, joining_code, deadline):
    # The Update Floor can still ask for the code to be typed.
    prompt = re.compile(
        rb"Comparison Code it shows: "
        rb"|Comparison Code: ([0-9]{6})\r?\nDoes this code match the one on your device\? \[y/N\] "
    )
    displayed_code = _read_until(descriptor, prompt, deadline).group(1)
    if displayed_code is not None and displayed_code != joining_code:
        raise TaskError("the devices showed different Comparison Codes")
    answer = joining_code if displayed_code is None else b"y"
    os.write(descriptor, answer + b"\n")


def _read_until(descriptor, pattern, deadline):
    """Read a pseudo-terminal until `pattern` appears in its output, and return the match."""
    output = b""
    while (found := pattern.search(output)) is None:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TaskError("pair did not show what the pairing waits for")
        if select.select([descriptor], [], [], remaining)[0]:
            try:
                chunk = os.read(descriptor, 4096)
            except OSError:
                chunk = b""
            if not chunk:
                raise TaskError("pair ended before the pairing finished")
            output += chunk
    return found


def _envelope(client, arguments, environment, status="ok", timeout=COMMAND):
    """Run `client` with `--json` and return its envelope, which must have `status`."""
    try:
        result = subprocess.run(
            [str(client), "--json", *arguments],
            env=environment,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=timeout,
        )
        envelope = json.loads(result.stdout)
    except (subprocess.TimeoutExpired, json.JSONDecodeError):
        raise TaskError(f"the {arguments[0]} command returned no envelope") from None
    if not isinstance(envelope, dict) or envelope.get("status") != status:
        code = ((envelope if isinstance(envelope, dict) else {}).get("error") or {}).get("code")
        raise TaskError(f"the {arguments[0]} command ended in {code}")
    return envelope


def _environment(account):
    """A minimal environment whose CLI state stays under `account`. The Core keeps its own in
    the account's home, and a user service reaches systemd through the runtime directory."""
    roots = {
        "HOME": Path.home(),
        "XDG_CONFIG_HOME": account / "config",
        "XDG_DATA_HOME": account / "data",
        "XDG_STATE_HOME": account / "state",
        "XDG_CACHE_HOME": account / "cache",
    }
    for key, directory in roots.items():
        if key != "HOME":
            directory.mkdir(parents=True, mode=0o700)
    runtime = Path(f"/run/user/{os.getuid()}")
    return {
        **{key: str(directory) for key, directory in roots.items()},
        **({"XDG_RUNTIME_DIR": str(runtime)} if runtime.is_dir() else {}),
        "PATH": "/usr/bin:/bin",
        "SHELL": "/bin/bash",
        "LANG": "C.UTF-8",
    }


@contextmanager
def _serving(core, environment, log):
    """Run `core` in the foreground until the block ends."""
    with open(log, "wb") as output:
        process = subprocess.Popen(
            [str(core), "internal", "serve", "--identity", "spaceterm"],
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=output,
            start_new_session=True,
        )
    try:
        yield process
    finally:
        if process.poll() is None:
            process.send_signal(signal.SIGTERM)
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def _outcome(client, arguments, environment):
    """`ok`, `cli_too_old` or `core_too_old` for an `incompatible_protocol` refusal by the side
    it names as older, or another error code."""
    return _result(client, arguments, environment)[0]


def _result(client, arguments, environment):
    """The command's `_outcome` and exit status, which is None when it did not exit in time."""
    try:
        result = subprocess.run(
            [str(client), "--json", *arguments],
            env=environment,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=COMMAND,
        )
    except subprocess.TimeoutExpired:
        return "timed out", None
    status = result.returncode
    try:
        envelope = json.loads(result.stdout)
        error = envelope.get("error") or {}
        code = error.get("code")
    except (json.JSONDecodeError, AttributeError):
        return f"exit {status} without an envelope", status
    if envelope.get("status") == "ok" and status == 0:
        return "ok", status
    if code == "incompatible_protocol":
        older = {"core": "cli_too_old", "machine": "core_too_old"}
        return older.get((error.get("details") or {}).get("update"), "an unnamed refusal"), status
    return (code if isinstance(code, str) and code.isidentifier() else f"exit {status}"), status


def _order(tag):
    return tuple(int(part) for part in tag[1:].split("."))


def _checked(arguments, step, environment=None):
    if subprocess.run(arguments, cwd=ROOT, env=environment, capture_output=True).returncode:
        raise TaskError(f"the compatibility {step} step failed")
