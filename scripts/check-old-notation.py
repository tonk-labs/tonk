#!/usr/bin/env python3
"""Find the notation tonk had before dialog 0.6 wherever it is still written.

A compiler finds what calls the old parser. It cannot find text put together
by hand: a string in Rust or a script, a help text, a template, a page. This
looks for the old forms in those and lists each with its line.

Usage: check-old-notation.py [PATH...]    (from anywhere in the repository)
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# What converts old notation reads it, and its tests write it. Plans and
# studies are kept as they were written on their day.
EXEMPT = (
    "rust/tonk-migration/",
    "rust/dialog-reactor/tests/stores/",
    "design/",
    "plan/",
    "plans/",
    "research/",
    "scripts/check-old-notation.py",
    "scripts/tests/test-check-old-notation.py",
)

# Where a line of it starts: of the file, of a string, or after a `\n` in one.
START = r"(?:^|[\"'`>]|\\n)[ \t]*"
FORMS = [
    # `todo!:`, `concept!: &todo`, `{head}!:`.
    (
        "a head with `!:`",
        re.compile(
            START + r"(?:[*(\[]*`?|on:\s+)(?:\w[\w./+*-]*|\$?\{\w*\})!:(?=\s|$|[\"'`\\{<&),.])",
            re.M,
        ),
    ),
    # No line of it ends in a comma, as one of an object in a script does.
    ("`this:` as a key", re.compile(START + r"this:\s+(?=[\w?{\"'*:$])(?![^\n\\]*,\s*$)", re.M)),
    ("`this:` in a `where:`", re.compile(r"\{\s*this:\s+\?")),
    ("`assert:` as a key", re.compile(START + r"(?:- )?assert:\s+(?=[\w?{\"'*$])(?![^\n\\]*,\s*$)", re.M)),
    ("`dialog-yaml`", re.compile(r"dialog-yaml")),
    ("asserted notation", re.compile(r"asserted[ -]notation", re.I)),
]

# Whose whole text a person or an agent reads, and whose strings alone count:
# `this: Entity` is a field in Rust and `assert: …` a property in JavaScript.
WHOLE = {".md", ".txt", ".html", ".clj", ".yaml", ".yml", ".sh", ".svg", ".css"}
STRINGS = {".rs", ".js", ".mjs", ".cjs", ".ts", ".tsx", ".py", ".swift", ".json", ".toml"}

COMMENT = r"//[^\n]*|/\*.*?\*/"
QUOTED = r'"(?:\\.|[^"\\])*"'
RUST = re.compile(
    rf'(?P<doc>//[^\n]*)|/\*.*?\*/|b?r(?P<h>#*)"(?P<raw>.*?)"(?P=h)|b?(?P<text>{QUOTED})'
    r"|'(?:\\.[^']*|[^\\'\n])'",
    re.S,
)
SCRIPT = re.compile(
    rf"(?P<doc>{COMMENT})|(?P<text>{QUOTED}|'(?:\\.|[^'\\\n])*'|`(?:\\.|[^`\\])*`)", re.S
)
PYTHON = re.compile(
    rf"(?P<doc>\#[^\n]*)|(?P<text>\"\"\".*?\"\"\"|'''.*?'''|{QUOTED}|'(?:\\.|[^'\\\n])*')", re.S
)


def readable(path, text):
    """The parts of `text` that say something, each with where it starts."""
    suffix = Path(path).suffix
    if suffix in WHOLE:
        yield 0, text
        return
    lexer = {".rs": RUST, ".py": PYTHON, ".toml": PYTHON}.get(suffix, SCRIPT)
    for found in lexer.finditer(text):
        for name, part in found.groupdict().items():
            if name == "h" or part is None:
                continue
            if name == "doc":
                # A comment's text, so that a form in it starts its line.
                part = re.sub(r"^[ \t]*(?://[/!]?|/\*+|\*|#)", lambda m: " " * len(m[0]), part, flags=re.M)
            yield found.start(name), part


def old_forms(path, text):
    """Each old form in `text`: its line, what it is, and the line's text."""
    found = set()
    for start, part in readable(path, text):
        for name, form in FORMS:
            for match in form.finditer(part):
                # Where the form ends: what precedes it may be a line above.
                at = match.start() + len(match[0].rstrip()) - 1
                found.add((text.count("\n", 0, start + at) + 1, name))
    lines = text.splitlines()
    return [(line, name, lines[line - 1].strip()[:100]) for line, name in sorted(found)]


def files(paths):
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", *paths],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    for path in listed.split("\0"):
        built = "/assets/" in path and path.endswith((".js", ".map")) and "/library/" not in path
        kept = Path(path).suffix in WHOLE | STRINGS
        if path and kept and not built and not path.startswith(EXEMPT):
            yield path


def main(paths):
    left = {}
    for path in files(paths or ["."]):
        full = ROOT / path
        if not full.is_file():
            continue
        found = old_forms(path, full.read_text(encoding="utf-8", errors="replace"))
        if found:
            left[path] = found
    for path, found in left.items():
        for line, name, text in found:
            print(f"{path}:{line}: {name}: {text}")
    if left:
        total = sum(map(len, left.values()))
        print(f"\n{total} places in {len(left)} files still write the notation from before dialog 0.6.")
        return 1
    print("No text of the notation from before dialog 0.6.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
