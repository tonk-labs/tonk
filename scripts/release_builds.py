#!/usr/bin/env python3
"""Find what builds a release of tonk without being meant to, or the reverse.

A release converts, for good and for everyone it is shared with, what an
earlier tonk wrote; every other build is a trial and leaves it as it is
(docs/releases.md). The build says which it is, in `TONK_BUILD` or by the name
of a Nix package. This reads whatever is written down in the repository and
lists each line that says `release` where nothing is published to the people
who use tonk, and each publisher that does not say it.

Usage: release_builds.py    (from anywhere in the repository)
"""

import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ".github/workflows/"

CLI = "tonk-cli-release"
PEER = "tonk-agent-peer-release"
UI = "tonk-ui-release"
CLOUDFLARE = "tonk-cloudflare-release-artifacts"
PACKAGES = (CLI, PEER, UI, CLOUDFLARE)
SETTING = "TONK_BUILD"
SAID = re.compile(r"\bTONK_BUILD\b|(?<![\w-])(?:" + "|".join(PACKAGES) + r")(?![\w-])")

# What each workflow that builds a release has to say. The first group runs for
# a tag, a push to `main` or a candidate alone. The second also runs for a pull
# request, so each line has to choose by the event.
ALWAYS = {
    WORKFLOWS + "release.yml": {CLI, PEER},
    WORKFLOWS + "cli-npm.yml": {CLI},
    WORKFLOWS + "cli-dev.yml": {CLI},
    WORKFLOWS + "release-readiness.yml": {CLOUDFLARE, SETTING},
}
BY_EVENT = {
    WORKFLOWS + "publish.yml": {CLOUDFLARE, SETTING},
    WORKFLOWS + "agent-peer.yml": {PEER},
    # Publishes nothing: it drives what the others publish from the same push,
    # or a release where somebody starts it by hand and asks for one.
    WORKFLOWS + "test.yml": {CLI, UI, SETTING},
    # A candidate has a version, and a pull request has none.
    WORKFLOWS + "cli.yml": {CLI},
}
CHOICE = re.compile(
    r"\s*[\w-]+: \$\{\{ (?P<when>.+?)"
    r" && '(?P<release>[\w-]+)' \|\| '(?P<trial>[\w-]+)' \}\}\s*"
)
PUSHED = "github.event_name == 'push'"
WHEN = {
    WORKFLOWS + "publish.yml": PUSHED,
    WORKFLOWS + "agent-peer.yml": PUSHED,
    WORKFLOWS + "test.yml": f"({PUSHED} || inputs.build == 'release')",
    WORKFLOWS + "cli.yml": "inputs.version != ''",
}

# The environments of wrangler.toml that people use; "" is production.
DEPLOYED = {"", "staging", "dev"}

# What defines the setting, explains it or reads it.
EXEMPT = (
    "docs/releases.md",
    "flake.nix",
    "rust/dialog-reactor/src/trial.rs",
    "rust/tonk-ui/src/account_flow.rs",
    "scripts/release_builds.py",
    "scripts/tests/test-release-builds.py",
    "wrangler.toml",
)

COMPILES = re.compile(r"\b(?:cargo build|worker-build|trunk build)\b")


def is_release(word):
    return word == "release" or word in PACKAGES


def code(text):
    """The lines of `text` with their numbers, without whole-line comments."""
    lines = enumerate(text.splitlines(), 1)
    return [(at, line) for at, line in lines if not line.lstrip().startswith("#")]


def triggers(text):
    """The `on:` block of a workflow."""
    block = re.search(r"^on:.*\n(?:(?:[ #].*)?\n)*", text, re.M)
    return "\n".join(line for _, line in code(block.group(0))) if block else ""


def refs(block, kind):
    """What `branches:` or `tags:` of a trigger names, in either YAML form."""
    named = []
    for found in re.finditer(rf"^( *){kind}:(.*)\n?((?:\1 *- .*\n?)*)", block, re.M):
        named += re.findall(r"[^\s\[\],'\"-][^\s\[\],'\"]*", found.group(2))
        named += [line.strip(" -'\"") for line in found.group(3).splitlines()]
    return named


def jobs(text):
    """The jobs of a workflow, by name."""
    body = text.partition("\njobs:\n")[2]
    parts = re.split(r"^  ([\w-]+):\s*$", body, flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def check_workflow(path, text):
    always = path in ALWAYS
    for at, line in code(text):
        if not SAID.search(line):
            continue
        choice = CHOICE.fullmatch(line)
        if choice:
            swapped = not is_release(choice["release"]) or is_release(choice["trial"])
            if swapped or choice["when"] != WHEN.get(path):
                yield f"{path}:{at}: builds a release where it has to build a trial"
        elif not always:
            yield f"{path}:{at}: says release whatever started the workflow"

    on = triggers(text)
    if always and "pull_request" in on:
        yield f"{path}: builds a release for a pull request"
    if set(refs(on, "branches")) - {"main"} or set(refs(on, "tags")) - {"v*"}:
        yield f"{path}: builds a release for a push of something else than main or a tag"
    push = re.search(r"^  push:(.*(?:\n    .*)*)", on, re.M)
    if push and not refs(push.group(1), "branches") + refs(push.group(1), "tags"):
        yield f"{path}: builds a release for a push of any branch"

    said = {word for _, line in code(text) for word in SAID.findall(line)}
    for missing in sorted((ALWAYS | BY_EVENT)[path] - said):
        yield f"{path}: publishes a release and does not say {missing}"
    for at, line in code(text):
        if always and re.search(r"\.#tonk-(?:cli|agent-peer|ui|cloudflare)\b", line):
            if not SAID.search(line):
                yield f"{path}:{at}: publishes a trial"
    if path.endswith("publish.yml"):
        for name, job in jobs(text).items():
            if COMPILES.search(job) and not re.search(r"^      TONK_BUILD: ", job, re.M):
                yield f"{path}: the job {name} compiles tonk and does not say which build it is"


def check_wrangler(text):
    config = tomllib.loads(text)
    named = {"": config} | config.get("env", {})
    for name, environment in named.items():
        said = CLOUDFLARE in environment.get("build", {}).get("command", "")
        if said != (name in DEPLOYED):
            what = "a release" if said else "a trial"
            yield f"wrangler.toml: {name or 'production'} is deployed as {what}"


def check(files):
    """Every fault in `files`, the text of each by its path."""
    faults = list(check_wrangler(files["wrangler.toml"]))
    for path in (*ALWAYS, *BY_EVENT):
        if path in files:
            faults += check_workflow(path, files[path])
        else:
            faults.append(f"{path}: is gone, and this check still names it")
    for path, text in sorted(files.items()):
        if path in ALWAYS or path in BY_EVENT or path in EXEMPT:
            continue
        for at, line in code(text):
            if SAID.search(line):
                faults.append(f"{path}:{at}: says which build it is, and publishes no release")
    return faults


def repository():
    """Every tracked file that says anything of it, and those that have to."""
    pattern = r"TONK_BUILD|tonk-[a-z-]+-release"
    found = subprocess.run(
        ["git", "grep", "-lIE", pattern], cwd=ROOT, capture_output=True, text=True, check=True
    ).stdout.splitlines()
    paths = {*found, "wrangler.toml", *ALWAYS, *BY_EVENT}
    return {path: (ROOT / path).read_text() for path in paths if (ROOT / path).is_file()}


if __name__ == "__main__":
    faults = check(repository())
    print("\n".join(faults) or "Only what publishes a release builds one.")
    sys.exit(1 if faults else 0)
