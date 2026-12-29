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
DOCS = ("rust/tonk-cli/src/guide*.md", "rust/tonk-notation/guide.md",
        "rust/tonk-cli/README.md", "rust/tonk-schema/README.md", "guide/src/**/*.md",
        "manual/**/*.md", "skills/**/*.md", "plugins/tonk/skills/**/*.md",
        ".claude/skills/tonk-bug/**/*.md", "mcp/README.md", "mcp/hosted/**/*.md")


def examples():
    for path in sorted({p for glob in DOCS for p in ROOT.glob(glob)}):
        text = path.read_text()
        for block in FENCE.finditer(text):
            tag = block["tag"].strip()
            line = text.count("\n", 0, block.start()) + 1
            if re.match(r"(?:dialog-)?ya?ml\b", tag):
                raise ValueError(f"{path}:{line}: obsolete example")
            if re.match(r"(?:clj|clojure|dialog)\b", tag):
                match = re.fullmatch(r'(?:clj|clojure|dialog)(?: error="([^"]+)")?', tag)
                if not match:
                    raise ValueError(f"{path}:{line}: unexpected fence {tag}")
                yield path, line, match[1] or "", block["body"]
            elif tag in ("sh", "bash", "shell", "text", ""):
                for doc in re.finditer(r"tonk eval -c '([^']*)'", block["body"]):
                    yield path, line + 1 + block["body"].count("\n", 0, doc.start()), "", doc[1]
    for path in sorted(ROOT.glob("mcp/fixtures/authoring/*")):
        if path.is_file():
            yield path, 1, "", path.read_text()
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
        print(f"Checked {len(inputs)} documents from {len(counts)} sources and verified the MCP bundle.")


if __name__ == "__main__":
    main()
