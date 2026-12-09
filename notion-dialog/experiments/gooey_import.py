"""Import a checkout of the Gooey design repository into a notion-dialog workspace.

One page per folder (its README.md is the page's body), one page per other
Markdown file, and one page per HTML screen, rendered as a canvas with its
local stylesheets and scripts inlined. Writes as a connected agent, so every
imported change is attributed, and records each file's page id in OUT.

usage: python3 -I gooey_import.py GOOEY_DIR BASE_URL TOKEN OUT_JSON
"""

import json
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT, BASE, TOKEN, OUT = Path(sys.argv[1]), sys.argv[2].rstrip("/"), sys.argv[3], Path(sys.argv[4])
SKIP = {".git", ".claude", "node_modules", "tests", "fonts"}


def call(cmd, **args):
    req = urllib.request.Request(
        f"{BASE}/api/{cmd}",
        data=json.dumps(args).encode(),
        headers={"Authorization": f"Bearer {TOKEN}", "content-type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            body = json.loads(r.read())
    except urllib.error.HTTPError as e:
        raise SystemExit(f"{cmd} failed: {e.code} {e.read()[:500]!r}")
    if "error" in body:
        raise SystemExit(f"{cmd} failed: {body['error']}")
    return body["result"]


def title_and_body(md, fallback):
    """The first level-one heading as the title, the rest as the body."""
    m = re.match(r"\s*#\s+(.+)\n", md)
    if m:
        return m.group(1).strip(), md[m.end():].lstrip("\n")
    return fallback, md


def inline(html, at):
    """Inline local stylesheets and scripts so the screen renders in a sandbox."""

    def css(m):
        href = m.group(1)
        if re.match(r"https?:", href):
            return m.group(0)
        path = (at.parent / href).resolve()
        if not path.is_file():
            return ""
        text = path.read_text(errors="replace")
        # Fonts and images stay where they are; the sandbox cannot load them.
        return f"<style>/* {href} */\n{text}\n</style>"

    def script(m):
        src = m.group(1)
        if re.match(r"https?:", src):
            return m.group(0)
        path = (at.parent / src).resolve()
        if not path.is_file():
            return ""
        attrs = ' type="module"' if 'type="module"' in m.group(0) else ""
        return f"<script{attrs}>/* {src} */\n{path.read_text(errors='replace')}\n</script>"

    html = re.sub(r'<link[^>]*rel="stylesheet"[^>]*href="([^"]+)"[^>]*>', css, html)
    html = re.sub(r'<link[^>]*rel="(?:preload|icon)"[^>]*>', "", html)
    html = re.sub(r'<script[^>]*src="([^"]+)"[^>]*>\s*</script>', script, html)
    return html


def main():
    made = {}
    commit = subprocess.run(
        ["git", "-C", str(ROOT), "log", "-1", "--format=%h %s"], capture_output=True, text=True
    ).stdout.strip()
    readme = (ROOT / "README.md").read_text() if (ROOT / "README.md").exists() else ""
    _, body = title_and_body(readme, "Gooey")
    root = call(
        "create_page",
        title="Gooey",
        icon="🎨",
        content=(
            f"Tonk's interface design repository (tonk-labs/gooey at {commit}), imported "
            "on 2026-12-09: a page per Markdown file, a rendered page per HTML screen.\n\n"
            + body
        ),
    )["id"]
    made[""] = root

    def walk(folder, parent):
        entries = sorted(p for p in folder.iterdir() if p.name not in SKIP and not p.name.startswith("."))
        for p in entries:
            rel = str(p.relative_to(ROOT))
            if p.is_dir():
                if not any(q.suffix in (".md", ".html") for q in p.rglob("*") if not (SKIP & set(q.parts))):
                    continue
                md = (p / "README.md").read_text() if (p / "README.md").exists() else ""
                title, body = title_and_body(md, p.name)
                page = call("create_page", parent=parent, title=f"{p.name}/", icon="📁",
                            content=(f"*{title}*\n\n" if title != p.name else "") + body)["id"]
                made[rel] = page
                if md:
                    made[rel + "/README.md"] = page
                walk(p, page)
            elif p.suffix == ".md" and p.name != "README.md":
                title, body = title_and_body(p.read_text(errors="replace"), p.stem)
                made[rel] = call("create_page", parent=parent, title=f"{p.name}: {title}" if title != p.stem else p.name,
                                 icon="📄", content=body)["id"]
            elif p.suffix == ".html":
                page = call("create_page", parent=parent, title=rel, icon="🖼️")["id"]
                call("insert_blocks", parent=page, blocks=[
                    {"type": "code", "language": "dialog-canvas", "text": inline(p.read_text(errors="replace"), p)},
                ])
                made[rel] = page
            print(rel, flush=True)

    walk(ROOT, root)
    OUT.write_text(json.dumps(made, indent=1))
    print(f"gooey: {len(made)} pages")


main()
