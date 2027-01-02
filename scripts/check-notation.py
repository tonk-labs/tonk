#!/usr/bin/env python3
"""Run from Tonk with a checkout of dialog-db's feat/notation-integration.

    python3 scripts/check-notation.py ../dialog-db

Use a complete clj or clojure fence per example. For an intended error add
`error="part of the diagnostic"` after the language. No space is opened.
"""
import argparse
import collections
import json
import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FENCE = re.compile(r"^ *(?P<open>`{3,}|~{3,})(?P<tag>[^\n]*)\n(?P<body>.*?)^ *(?P=open) *$", re.M | re.S)
DOCS = ("rust/tonk-cli/src/guide*.md", "rust/tonk-cli/README.md", "rust/tonk-schema/README.md", "guide/src/**/*.md",
        "manual/**/*.md", "skills/**/*.md", "plugins/tonk/skills/**/*.md",
        ".claude/skills/tonk-bug/**/*.md", "mcp/README.md", "mcp/hosted/**/*.md",
        ".claude/skills/schema-first/**/*.md", "rust/tonk-worker/src/router/hosted/mcp/*.md")


SWIFT = re.compile(r'"""\n(?P<block>.*?)\n *"""|"(?P<line>(?:\\.|[^"\\\n])*)"', re.S)
INLINE = re.compile(r"tonk eval -c '([^']*)'")
FORM = re.compile(r"\((?:select|assert|retract|rule|induce|concept|view/html)\s")
OLD = re.compile(r"(?:\b(?:concept|attribute|command|view|rule|event|route)!:|`this:|`concept:)")


def inline(path, text, start):
    for doc in INLINE.finditer(text):
        yield path, start + text.count("\n", 0, doc.start()), "", doc[1]
    if re.search(r"tonk eval (?:-c|--command)\s", INLINE.sub("", text)):
        raise ValueError(f"{path}:{start}: use single quotes for inline documents")


def markdown(path):
    text = path.read_text()
    for block in FENCE.finditer(text):
        tag = block["tag"].strip()
        line = text.count("\n", 0, block.start()) + 1
        if re.match(r"(?:dialog-)?ya?ml\b", tag, re.I):
            raise ValueError(f"{path}:{line}: obsolete example")
        if re.match(r"(?:clj|clojure|dialog)\b", tag):
            match = re.fullmatch(r'(?:clj|clojure|dialog)(?: error="([^"]+)")?', tag)
            if not match:
                raise ValueError(f"{path}:{line}: unexpected fence {tag}")
            yield path, line, match[1] or "", block["body"]
        else:
            yield from inline(path, block["body"], line + 1)
            if FORM.search(INLINE.sub("", block["body"])):
                raise ValueError(f"{path}:{line}: put notation in a clj fence")
    prose = FENCE.sub(lambda block: "\n" * block[0].count("\n"), text)
    if FORM.search(INLINE.sub("", prose)) or re.search(r"^ *(?:```|~~~)", prose, re.M):
        raise ValueError(f"{path}: unfenced notation or unclosed fence")
    if OLD.search(text):
        raise ValueError(f"{path}: obsolete notation")
    yield from inline(path, prose, 1)


def swift(path):
    """Each string of the macOS app that is a document. `names + "…"` is one
    with the block bound to `names` before it."""
    text = path.read_text()
    names = ""
    for doc in SWIFT.finditer(text):
        before = text[:doc.start()]
        body = doc["block"] if doc["block"] is not None else doc["line"].replace('\\"', '"')
        if not re.match(r"\s*\((?:concept|select|assert|retract|rule|:)", body):
            continue
        body = re.sub(r"\\\([\w.]+\)", "did:key:zExample", body)
        if before.endswith("let names = "):
            names = body
        elif before.endswith("names + "):
            body = names + "\n" + body
        yield path, before.count("\n") + 1, "", body


def examples():
    for path in sorted({p for glob in DOCS for p in ROOT.glob(glob)}):
        yield from markdown(path)
    # Rust's after_help strings contain shell examples on one physical line.
    cli = ROOT / "rust/tonk-cli/src/bin/tonk.rs"
    for n, line in enumerate(cli.read_text().splitlines(), 1):
        if "after_help" in line:
            yield from inline(cli, line, n)
    for path in sorted(ROOT.glob("mcp/fixtures/authoring/*")):
        if path.is_file():
            yield path, 1, "", path.read_text()
    for path in sorted(ROOT.glob("desktop/examples/*.notation")):
        yield path, 1, "", path.read_text()
    for path in sorted(ROOT.glob("desktop/Sources/Tonk/*.swift")):
        yield from swift(path)
    for path in sorted(ROOT.glob("mcp/hosted/**/*.mjs")):
        text = path.read_text()
        for doc in re.finditer(r"""\bdocument:\s*(['"`])((?:\\.|(?!\1).)*)\1""", text, re.S):
            line = text.count("\n", 0, doc.start()) + 1
            yield path, line, "", doc[2].replace(r"\n", "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dialog", type=Path, help="dialog-db checkout")
    args = parser.parse_args()
    rust = args.dialog.resolve() / "rust"
    if not (rust / "dialog-notation/Cargo.toml").is_file():
        parser.error("expected a dialog-db checkout containing rust/dialog-notation")
    counts = collections.Counter()
    negative = 0
    with tempfile.TemporaryDirectory() as folder:
        work = Path(folder)
        manifest = work / "Cargo.toml"
        (work / "Cargo.lock").write_bytes((rust.parent / "Cargo.lock").read_bytes())
        manifest.write_text(f"""[package]
name = "tonk-guide-check"
version = "0.0.0"
edition = "2024"
[[bin]]
name = "tonk-guide-check"
path = {json.dumps(str(ROOT / 'scripts/notation/main.rs'))}
[dependencies]
dialog-notation = {{ path = {json.dumps(str(rust / 'dialog-notation'))}, default-features = false, features = ["inspect"] }}
dialog-html = {{ path = {json.dumps(str(rust / 'dialog-html'))} }}
[profile.dev]
debug = 0
""")
        cargo = ["cargo", "run", "--quiet", "--manifest-path", str(manifest),
                 "--target-dir", str(ROOT / "target/guide-check"), "--"]
        inputs = []
        for path, line, error, body in examples():
            name = path.relative_to(ROOT)
            counts[name] += 1
            negative += bool(error)
            case = work / f"{len(inputs)}.clj"
            case.write_text(f"{name}:{line}\n{error}\n{body}")
            inputs.append(case)
        if not inputs:
            raise SystemExit("No examples found")
        for name, count in counts.items():
            print(f"{name}: {count}")
        if subprocess.run(cargo + inputs, cwd=ROOT).returncode:
            raise SystemExit("Notation check failed")
        subprocess.run(["node", "mcp/scripts/build-authoring-guides.mjs", "--check"],
                       cwd=ROOT, check=True)
        print(f"Checked {len(inputs)} documents ({negative} expected errors) from {len(counts)} sources and verified the MCP bundle.")


if __name__ == "__main__":
    main()
