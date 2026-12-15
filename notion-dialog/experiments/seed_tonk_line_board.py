"""Seed the "Tonk line" board for the handoff experiment.

usage: python3 -I seed_tonk_line_board.py BASE_URL TOKEN GOOEY_PAGES_JSON [BOARD]
"""

import json
import sys
import urllib.request

BASE, TOKEN, PAGES = sys.argv[1].rstrip("/"), sys.argv[2], json.load(open(sys.argv[3]))

# Tonk team issues found by searching the corpus for FAB and FABB.
RETIRE_FAB = "arcc4o6gop0w"
REWORK_FABB_HUB = "lkf10x4b68v3"
FAB_MOBILE = "pobib70tx4ke"
MEMBERS_OFF_SCREEN = "xoyxz354xyg6"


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


def card(path, **extra):
    return {"target": PAGES[path], **extra}


board = sys.argv[4] if len(sys.argv) > 4 else call("create_page", title="Tonk line", icon="〰️", layout="board")["id"]
call("add_to_board", id=board, items=[
    {"id": "spec", "section": "Spec: Tonk's line under a space", "items": [
        {"id": "goal", "color": "yellow", "text":
            "**Goal.** In a browser, a space fills its tab and Tonk draws one thing there: its line, "
            "*under* the space, never over it. The FABB goes."},
        card("in-browser/SPACE.md", id="space-md", right_of="goal"),
        card("in-browser/screens/space.html", id="space-screen", below="space-md"),
        {"id": "done", "color": "green", "below": "goal", "text":
            "**Done when**\n- every space in a browser has the line under it, guests too\n"
            "- the FABB is not drawn in a browser\n- the logotype opens the hub in the `tonk-hub` tab\n"
            "- page steps, their lists, keys and narrow windows behave as SPACE.md says"},
        {"id": "scope", "color": "pink", "below": "done", "text":
            "**Not in this change.** The hub itself (HUB.md): the FABB's actions move there, "
            "but the hub isn't drawn yet."},
    ]},
    {"id": "design", "section": "Design context (Gooey)", "right_of": "spec", "items": [
        card("in-browser/README.md", id="inbrowser-readme"),
        card("in-browser/HUB.md", id="hub-md", below="inbrowser-readme"),
        card("in-browser/PAGES.md", id="pages-md", below="hub-md"),
        card("in-browser/HISTORY.md", id="history-md", right_of="inbrowser-readme"),
        card("in-browser/DESIGN.md", id="design-md", below="history-md"),
    ]},
    {"id": "team", "section": "From the team", "below": "design", "items": [
        {"id": "retire", "target": RETIRE_FAB},
        {"id": "rework", "target": REWORK_FABB_HUB, "right_of": "retire"},
        {"id": "mobile", "target": FAB_MOBILE, "below": "retire"},
        {"id": "members", "target": MEMBERS_OFF_SCREEN, "below": "rework"},
    ]},
    {"id": "code", "section": "Where it is in code", "below": "spec", "items": [
        {"id": "code-fab", "color": "blue", "text":
            "`rust/tonk-fab`: the FABB element (`<tonk-fab>`, hosted by `<tonk-fab-portal>`)."},
        {"id": "code-gooey", "color": "blue", "below": "code-fab", "text":
            "Gooey's in-browser styles are vendored in `rust/tonk-core/assets/library/gooey/` "
            "(`fabb.js`, `fabb-*.css`, `tonk-look.css`); `space-line.css` is not there yet."},
        {"id": "code-tests", "color": "blue", "below": "code-gooey", "text":
            "`rust/tonk-ui/src/account_flow.rs` tests drive account tasks through `tonk-fab` and `.fabb-*`."},
    ]},
    {"id": "open", "section": "Open", "right_of": "code", "items": [
        {"id": "q-actions", "text": "Until the hub is drawn, where do the FABB's actions go: share, connect a tool, account tasks?"},
        {"id": "q-desktop", "text": "Browser only, or does tonk-desktop lose the FABB too?", "below": "q-actions"},
        {"id": "q-vendor", "text": "Bring Gooey's `space-line.css` in as vendored, or port it?", "below": "q-desktop"},
    ]},
])
print(board)
