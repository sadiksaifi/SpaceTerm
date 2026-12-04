"""Pull requests build the mobile crates whenever a crate the external consumer compiles
changes."""

import runpy
import tomllib
import unittest

from spaceterm_tasks import ROOT

WORKFLOW = ROOT / ".github/workflows/mobile-crates.yml"


def path_filters(text):
    """Read the path-filter groups that select which checks a pull request runs."""
    groups, name = {}, None
    for line in text.split("filters: |\n", 1)[1].splitlines():
        if not line.startswith(" " * 12):
            break
        entry = line.strip()
        if entry.endswith(":"):
            name = entry.removesuffix(":")
            groups[name] = []
        else:
            groups[name].append(entry.removeprefix("- ").strip("'"))
    return groups


def load(path):
    with path.open("rb") as file:
        return tomllib.load(file)


def compiled_crate_directories(crates):
    """Follow path dependencies from the named workspace crates."""
    workspace = load(ROOT / "Cargo.toml").get("workspace", {}).get("dependencies", {})
    names = {
        load(path)["package"]["name"]: path.parent for path in ROOT.glob("crates/*/Cargo.toml")
    }
    compiled, pending = set(), [names[crate] for crate in crates]
    while pending:
        directory = pending.pop()
        if directory in compiled:
            continue
        compiled.add(directory)
        manifest = load(directory / "Cargo.toml")
        scopes = [manifest, *manifest.get("target", {}).values()]
        for scope in scopes:
            for kind in ("dependencies", "build-dependencies"):
                for name, spec in scope.get(kind, {}).items():
                    if not isinstance(spec, dict):
                        continue
                    if spec.get("workspace"):
                        spec, base = workspace.get(name, {}), ROOT
                    else:
                        base = directory
                    if isinstance(spec, dict) and "path" in spec:
                        pending.append((base / spec["path"]).resolve())
    return compiled


class MobileCratesWorkflowTests(unittest.TestCase):
    def test_mobile_builds_run_when_any_crate_the_consumer_compiles_changes(self):
        consumer = runpy.run_path(str(ROOT / "mise-tasks/check/mobile-consumer.py"))
        mobile = path_filters(WORKFLOW.read_text())["mobile"]
        for directory in sorted(compiled_crate_directories(consumer["CRATES"])):
            relative = directory.relative_to(ROOT).as_posix()
            with self.subTest(crate=relative):
                self.assertIn(f"{relative}/**", mobile)
