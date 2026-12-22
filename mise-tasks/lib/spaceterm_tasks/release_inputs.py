"""Transfer only compiled products between credential-free builds and protected signing."""

import json
import os
import shutil
import tarfile
import tempfile
from pathlib import Path

from spaceterm_tasks import TaskError, macos_signing, release, release_plan, sparkle
from spaceterm_tasks.cargo import build_executable
from spaceterm_tasks.core_package import (
    TARGETS,
    compile_unsigned,
    executable_path,
    host_target,
    sign_unsigned,
    verify_linux_executable,
)
from spaceterm_tasks.packaging import (
    DESKTOP_FLOOR,
    DIST,
    RELEASE_FLOOR,
    RELEASE_NOTES,
    checked,
    packaged_environment,
)
from spaceterm_tasks.update_signing import sha256

DARWIN = TARGETS["darwin"]


def verify_compiled(executable, target):
    if target == DARWIN:
        if checked(
            ["lipo", "-archs", str(executable)], "compiled architecture unavailable", text=True
        ).split() != ["arm64"]:
            raise TaskError("compiled macOS products require Apple Silicon code")
        build = checked(
            ["xcrun", "vtool", "-show-build", str(executable)],
            "compiled deployment target unavailable",
            text=True,
        )
        if "minos 26.0" not in " ".join(build.split()):
            raise TaskError("compiled macOS products require deployment target 26.0")
    else:
        verify_linux_executable(executable)
        program = checked(["readelf", "-l", str(executable)], "compiled interpreter unavailable")
        if b"[Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]" not in program:
            raise TaskError("compiled Linux products require the glibc dynamic loader")


def compile_products():
    """Compile this host's Core, and on a Mac the desktop."""
    plan = release_plan.load()
    target = host_target()
    with tempfile.TemporaryDirectory(dir=DIST, prefix=".compile-") as temporary:
        tree = Path(temporary) / "inputs"
        tree.mkdir()
        core = compile_unsigned("spaceterm", plan["tag"], destination=tree / "core")
        verify_compiled(core / executable_path(target, "spaceterm"), target)
        if target == DARWIN:
            source = json.loads((core / "build.json").read_bytes())["source_sha256"]
            compile_desktop(plan, source, tree / "desktop")
        (tree / "manifest.json").write_text(
            json.dumps(
                {
                    "source": plan["source"],
                    "plan_sha256": sha256(release_plan.PLAN),
                    "target": target,
                    "files": {
                        str(path.relative_to(tree)): sha256(path)
                        for path in tree.rglob("*")
                        if path.is_file()
                    },
                }
            )
            + "\n"
        )
        output = DIST / "compiled" / target
        output.mkdir(parents=True, exist_ok=True)
        with tarfile.open(output / "inputs.tar.gz", "w:gz") as archive:
            archive.add(tree, arcname="inputs")


def compile_desktop(plan, source, destination):
    environment = macos_signing.signing_environment(packaged_environment(plan["tag"]))
    environment.update(
        {
            RELEASE_FLOOR: plan["floors"]["core"],
            DESKTOP_FLOOR: plan["floors"]["desktop"],
            RELEASE_NOTES: str(release.NOTES),
            "SPACETERM_CLI_SOURCE_STATE": source,
            "SPACETERM_SPARKLE_DIR": str(sparkle.directory()),
        }
    )
    executable, metadata = build_executable(
        "--release",
        "--locked",
        "--no-default-features",
        "--features",
        "desktop",
        env=environment,
        metadata="desktop-build-info.json",
    )
    verify_compiled(executable, DARWIN)
    destination.mkdir()
    shutil.copyfile(executable, destination / "spaceterm-desktop")
    (destination / "spaceterm-desktop").chmod(0o755)
    (destination / "desktop-build-info.json").write_bytes(metadata)


def unpack_products(path):
    plan = release_plan.load()
    destination = DIST / "compiled-inputs"
    shutil.rmtree(destination, ignore_errors=True)
    destination.mkdir()
    with tarfile.open(path, "r:gz") as archive:
        if any(
            not (entry.isfile() or entry.isdir())
            or entry.name.startswith("/")
            or ".." in Path(entry.name).parts
            for entry in archive
        ):
            raise TaskError("compiled inputs contain unsupported archive entries")
        archive.extractall(destination, filter="data")
    tree = destination / "inputs"
    manifest = json.loads((tree / "manifest.json").read_bytes())
    files = {
        str(path.relative_to(tree)): sha256(path)
        for path in tree.rglob("*")
        if path.is_file() and path != tree / "manifest.json"
    }
    if (
        manifest["source"] != plan["source"]
        or manifest["plan_sha256"] != sha256(release_plan.PLAN)
        or manifest["target"] != host_target()
        or manifest["files"] != files
    ):
        raise TaskError("compiled inputs differ from the exact release plan")
    return tree


def sign_core(path):
    tree = unpack_products(path)
    plan = release_plan.load()
    target = host_target()
    retained = DIST / "notarization/final-core" / target
    destination = release.CORE / target
    if all((retained / name).is_file() for name in release.CORE_FILES):
        with tempfile.TemporaryDirectory(dir=DIST, prefix=".restore-core-") as temporary:
            release.verified_core(
                retained,
                target,
                plan["version"],
                plan["floors"]["core"],
                Path(temporary),
                execute=False,
            )
        shutil.copytree(retained, destination, dirs_exist_ok=True)
        return
    archive, signature = sign_unsigned(tree / "core", identity="spaceterm", release_tag=plan["tag"])
    destination.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(archive, destination / "artifact.tar.gz")
    shutil.copyfile(signature, destination / "artifact.sig")
    (destination / "artifact.sha256").write_text(sha256(archive) + "\n")
    shutil.copytree(destination, retained, dirs_exist_ok=True)


def package_desktop(path):
    """Package the compiled desktop, whose notes it already embeds, without Cargo.

    Publication, not packaging, requires the native Core verification evidence, so packaging
    runs while the Core verifiers run.
    """
    from spaceterm_tasks import package_macos

    tree = unpack_products(path)
    plan = release_plan.load()
    os.environ["SPACETERM_CLI_ARTIFACTS"] = str(release.core_catalog(release.CORE).resolve())
    package_macos.package(plan["tag"], compiled=tree, execute=False)
    release.appcast(plan["tag"])
    write_evidence(plan)


def core_digests():
    return {
        target: sha256(release.CORE / target / "artifact.tar.gz") for target in TARGETS.values()
    }


def desktop_evidence(plan):
    return {
        "source": plan["source"],
        "plan_sha256": sha256(release_plan.PLAN),
        "core": core_digests(),
        "files": {
            path.name: sha256(path)
            for path in release.DESKTOP.iterdir()
            if path.name != "evidence.json"
        },
    }


def write_evidence(plan):
    """Record equality of both finalized Core archives with the desktop's resources."""
    resources = DIST / "SpaceTerm.app/Contents/Resources/core-artifacts"
    evidence = desktop_evidence(plan)
    if evidence["core"] != {
        target: sha256(resources / target / "artifact.tar.gz") for target in TARGETS.values()
    }:
        raise TaskError("the desktop changed its finalized Core archive bytes")
    (release.DESKTOP / "evidence.json").write_text(json.dumps(evidence) + "\n")


def verify_evidence(plan):
    require_core_evidence(plan)
    expected = desktop_evidence(plan)
    if json.loads((release.DESKTOP / "evidence.json").read_bytes()) != expected:
        raise TaskError("the desktop evidence differs from the finalized Core archive bytes")
    proof = json.loads((DIST / "desktop-verification" / f"{DARWIN}.json").read_bytes())
    if proof != {
        "schema": 1,
        "kind": "desktop-verification",
        "source_sha": plan["source"],
        "plan_sha256": expected["plan_sha256"],
        "asset_sha256": sha256(release.DESKTOP / release.dmg_name(plan["version"])),
        "core_sha256": expected["core"],
    }:
        raise TaskError("native desktop verification differs from the final signed bytes and plan")
    smoke = json.loads((DIST / "floor-smoke.json").read_bytes())
    if (
        smoke["source"] != plan["source"]
        or smoke["tag"] != plan["tag"]
        or smoke["sha256"] != expected["core"][TARGETS["linux"]]
    ):
        raise TaskError("the floor smoke did not exercise these exact final Core bytes")


def core_evidence(plan, target):
    return {
        "source": plan["source"],
        "plan_sha256": sha256(release_plan.PLAN),
        "target": target,
        "verified": True,
        "files": {name: sha256(release.CORE / target / name) for name in release.CORE_FILES},
    }


def verify_core():
    """Execute final Core bytes only on a runner that never receives release secrets."""
    require_no_credentials()
    plan = release_plan.load()
    target = host_target()
    with tempfile.TemporaryDirectory(dir=DIST, prefix=".verify-core-") as temporary:
        release.verified_core(
            release.CORE / target, target, plan["version"], plan["floors"]["core"], Path(temporary)
        )
    output = DIST / "core-verification"
    output.mkdir(exist_ok=True)
    (output / f"{target}.json").write_text(json.dumps(core_evidence(plan, target)) + "\n")


def require_no_credentials():
    private = (
        "SPACETERM_RELEASE_UPDATE_ED25519_SEED",
        "SPACETERM_RELEASE_DEVID_P12_BASE64",
        "SPACETERM_RELEASE_DEVID_P12_PASSWORD",
        "SPACETERM_RELEASE_NOTARY_P8",
        "HOMEBREW_TAP_PAT",
    )
    if any(os.environ.get(name) for name in private):
        raise TaskError("executable verification requires a credential-free job")


def verify_desktop():
    """Call the native desktop verifier only after signing, in a separate no-secret job."""
    require_no_credentials()
    from spaceterm_tasks.desktop_manifest import verify_desktop_release

    plan = release_plan.load()
    proof = verify_desktop_release(
        release.DESKTOP / release.dmg_name(plan["version"]),
        plan["tag"],
        source_sha=plan["source"],
        plan_sha256=sha256(release_plan.PLAN),
        core_digests=core_digests(),
    )
    output = DIST / "desktop-verification"
    output.mkdir(exist_ok=True)
    (output / f"{DARWIN}.json").write_text(json.dumps(proof) + "\n")


def require_core_evidence(plan):
    for target in TARGETS.values():
        path = DIST / "core-verification" / f"{target}.json"
        if json.loads(path.read_bytes()) != core_evidence(plan, target):
            raise TaskError("native Core verification differs from the final signed bytes and plan")
