"""Import a Tonk team space export into a notion-dialog workspace.

Reads the JSON files exported from Tonk (one array of {this, fields} per
concept, or a raw tonk_query response) and writes through notion-dialog's
command API as a connected agent, so every imported change is attributed.

usage: python3 -I tonk_import.py EXPORT_DIR BASE_URL TOKEN SECTION...
sections: issues vault logs journal planning
"""

import json
import re
import sys
import urllib.request
from collections import defaultdict
from pathlib import Path

EXPORT, BASE, TOKEN = Path(sys.argv[1]), sys.argv[2].rstrip("/"), sys.argv[3]
STATE = EXPORT / "import-state.json"
state = json.loads(STATE.read_text()) if STATE.exists() else {}


def save_state():
    STATE.write_text(json.dumps(state, indent=1))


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


def rows(name):
    """Records of one exported concept, deduped by entity."""
    files = sorted(EXPORT.glob(f"{name}.json")) or sorted(EXPORT.glob(f"{name}-[0-9]*.json"))
    seen = {}
    for f in files:
        data = json.loads(f.read_text())
        if isinstance(data, dict):
            data = [r for m in data["matches_after"] for r in m["results"]]
        for r in data:
            seen.setdefault(r["this"], r)
    return list(seen.values())


def root():
    if "root" not in state:
        state["root"] = call(
            "create_page",
            title="Tonk team",
            icon="🐚",
            content=(
                "Imported from the Tonk team space (read through the Tonk MCP) "
                "on 2026-12-08. Everything below was written by the *Tonk import* "
                "agent; page history shows it.\n"
            ),
        )["id"]
        save_state()
    return state["root"]


def day(stamp):
    """YYYY-MM-DD from an ISO stamp or epoch milliseconds/seconds, else None."""
    if stamp in (None, ""):
        return None
    if isinstance(stamp, (int, float)):
        import datetime

        secs = stamp / 1000 if stamp > 1e11 else stamp
        return datetime.datetime.fromtimestamp(secs, datetime.timezone.utc).strftime("%Y-%m-%d")
    m = re.match(r"\d{4}-\d{2}-\d{2}", str(stamp))
    return m.group(0) if m else None


PEOPLE = json.loads((EXPORT / "person.json").read_text())


def person(did):
    return PEOPLE.get(did, {}).get("name")


# ---------------------------------------------------------------- issues

STATUS = {
    "triage": ("Triage", "todo", "gray"),
    "todo": ("Todo", "todo", "default"),
    "in-progress": ("In progress", "in_progress", "blue"),
    "done": ("Done", "complete", "green"),
    "canceled": ("Canceled", "complete", "red"),
}
PRIORITY = {
    "urgent": ("Urgent", "red"),
    "high": ("High", "orange"),
    "medium": ("Medium", "yellow"),
    "low": ("Low", "gray"),
    "none": ("No priority", "default"),
}
LABEL_COLORS = ["purple", "blue", "green", "yellow", "orange", "pink", "brown", "red", "gray"]


def issues():
    bugs = sorted(rows("bug"), key=lambda r: r["fields"].get("ordering") or 0)
    links = json.loads((EXPORT / "bug-label.json").read_text())["matches_after"]
    label_name = {r["this"]: r["fields"]["name"] for r in links[1]["results"]}
    labels_of = defaultdict(list)
    for r in links[0]["results"]:
        if r["fields"]["label"] in label_name:
            labels_of[r["this"]].append(label_name[r["fields"]["label"]])
    activity = defaultdict(list)
    for r in rows("issue-activity"):
        activity[r["fields"].get("issue")].append(r["fields"])

    if "issues" not in state:
        names = sorted({n for ls in labels_of.values() for n in ls})
        people = sorted({person(b["fields"]["assignee"]) for b in bugs} - {None})
        db = call(
            "create_database",
            parent=root(),
            title="Issues",
            icon="🐞",
            properties=[
                {"type": "title", "name": "Title"},
                {"name": "ID", "type": "text"},
                {
                    "name": "Status",
                    "type": "status",
                    "options": [{"name": n, "group": g, "color": c} for n, g, c in STATUS.values()],
                },
                {
                    "name": "Priority",
                    "type": "select",
                    "options": [{"name": n, "color": c} for n, c in PRIORITY.values()],
                },
                {"name": "Assignee", "type": "select", "options": people},
                {
                    "name": "Labels",
                    "type": "multi_select",
                    "options": [
                        {"name": n, "color": LABEL_COLORS[i % len(LABEL_COLORS)]}
                        for i, n in enumerate(names)
                    ],
                },
                {"name": "Number", "type": "number"},
            ],
        )
        props = {p["name"]: p["id"] for p in db["properties"]}
        call("update_view", id=db["view"], name="All issues", config={
            "sorts": [{"property": props["Number"], "direction": "desc"}],
            "hidden": [props["Number"]],
        })
        call("add_view", database=db["id"], type="board", name="Board", config={
            "group_by": props["Status"],
            "hidden": [props["Number"]],
        })
        state["issues"] = {"db": db["id"], "rows": {}}
        save_state()
    st = state["issues"]
    for b in bugs:
        if b["this"] in st["rows"]:
            continue
        f = b["fields"]
        body = (f.get("detail") or "").strip()
        acts = sorted(activity.get(b["this"], []), key=lambda a: a.get("at") or "")
        if acts:
            body += "\n\n## Activity\n\n"
            for a in acts:
                who = a.get("name") or person(a.get("author")) or "someone"
                when = (a.get("at") or "")[:16].replace("T", " ")
                text = (a.get("body") or "").strip()
                if a.get("kind") == "comment":
                    quoted = "\n".join("> " + line for line in text.splitlines())
                    body += f"**{who}** commented, {when}\n\n{quoted}\n\n"
                else:
                    body += f"- {who} {text} ({when})\n"
        values = {
            "ID": f.get("ident") or "",
            "Status": STATUS.get(f.get("status"), STATUS["triage"])[0],
            "Priority": PRIORITY.get(f.get("priority"), PRIORITY["none"])[0],
            "Labels": labels_of.get(b["this"], []),
            "Number": f.get("ordering"),
        }
        if person(f.get("assignee")):
            values["Assignee"] = person(f["assignee"])
        row = call(
            "create_row",
            database=st["db"],
            title=f.get("title") or f.get("ident") or "Untitled",
            values=values,
            content=body,
        )
        st["rows"][b["this"]] = row["id"]
        if len(st["rows"]) % 25 == 0:
            save_state()
            print(f"issues: {len(st['rows'])}/{len(bugs)}", flush=True)
    save_state()
    print(f"issues: {len(st['rows'])} rows, {sum(map(len, labels_of.values()))} labels, "
          f"{sum(map(len, activity.values()))} activity items")


# ---------------------------------------------------------------- helpers


def once(key, make):
    """Create something once; remember its id in the state file."""
    made = state.setdefault("made", {})
    if key not in made:
        made[key] = make()
        save_state()
    return made[key]


def page(key, title, parent=None, content="", icon=None):
    args = {"title": title, "content": content, "parent": parent or root()}
    if icon:
        args["icon"] = icon
    return once(key, lambda: call("create_page", **args)["id"])


def database(key, title, properties, parent=None, icon=None, views=()):
    def make():
        db = call("create_database", parent=parent or root(), title=title, icon=icon or "",
                  properties=properties)
        props = {p["name"]: p["id"] for p in db["properties"]}
        for kind, name, config in views:
            call("add_view", database=db["id"], type=kind, name=name, config=config(props))
        return {"id": db["id"], "props": props, "view": db["view"]}

    return once(key, make)


def row(key, db, title, values=None, content=""):
    vals = {k: v for k, v in (values or {}).items() if v not in (None, "", [])}
    return once(key, lambda: call("create_row", database=db["id"], title=title or "Untitled",
                                  values=vals, content=content)["id"])


def num(v):
    try:
        return float(v)
    except (TypeError, ValueError):
        return None


def stamp_day(v):
    n = num(v)
    return day(n) if n is not None and n > 1e9 else day(v)


def strip_title(md, title):
    """Drop a leading '# title' heading that repeats the page title."""
    lines = md.lstrip().splitlines()
    if lines and lines[0].lstrip("# ").strip() == (title or "").strip():
        return "\n".join(lines[1:]).lstrip("\n")
    return md


# ---------------------------------------------------------------- vault


def vault():
    nodes = [r for r in json.load(open(EXPORT / "file-node.json"))["matches_after"][0]["results"]]
    docs = {r["this"]: r["fields"].get("content") or "" for r in rows("file-doc")}
    too_large = set((EXPORT / "file-doc-too-large.txt").read_text().split()) \
        if (EXPORT / "file-doc-too-large.txt").exists() else set()
    by_key = {n["fields"]["key"]: n for n in nodes}
    top = page("vault", "Vault", icon="🗄️",
               content="The Tonk team's file vault, folder by folder.")

    def parent_of(n):
        p = by_key.get(n["fields"].get("parent"))
        return place(p) if p else top

    def place(n):
        f = n["fields"]
        if f["kind"] == "folder":
            return page("v:" + n["this"], f["name"], parent_of(n), icon="📁")
        if n["this"] in too_large:
            body = ("*Not imported: this document is about 3.5 MB, larger than the Tonk "
                    "MCP's 1 MB read limit, so it could not be read.*")
        else:
            raw = docs.get(n["this"], "")
            try:
                body = json.loads(raw).get("markdown") or ""
            except ValueError:
                body = raw
            body = strip_title(body, f["name"])
        return page("v:" + n["this"], f["name"], parent_of(n), content=body)

    for n in sorted(nodes, key=lambda n: (n["fields"].get("order") or "")):
        place(n)
    print(f"vault: {sum(1 for n in nodes if n['fields']['kind'] == 'folder')} folders, "
          f"{sum(1 for n in nodes if n['fields']['kind'] == 'doc')} docs")


# ---------------------------------------------------------------- research


def parse_prose(text):
    if text.startswith("Tonk-Prose-Version"):
        text = text.partition("\r\n\r\n")[2]
    meta, body = {}, text
    m = re.match(r"\s*---\s*\n(.*?)\n---\s*\n", text, re.S)
    if m:
        body = text[m.end():]
        for line in m.group(1).splitlines():
            k, sep, v = line.partition(":")
            if sep and not line.startswith(" ") and v.strip() not in ("", ">", "|"):
                meta[k.strip()] = v.strip().strip('"')
    title = meta.get("title")
    if not title:
        h = re.search(r"^#{1,3} +(.+)$", body, re.M)
        first = body.strip().splitlines()
        title = h.group(1).strip() if h else (first[0][:80] if first else "")
    return title.replace("\\", ""), meta, strip_title(body, title)


def research():
    top = page("research", "Research", icon="🔬",
               content="Research reports, interview syntheses and readouts kept as prose in the "
                       "Tonk team space.")
    seen, n = set(), 0
    for r in rows("prose"):
        text = (r["fields"].get("content") or "").strip()
        if not text:
            continue
        title, meta, body = parse_prose(text)
        if not body.strip() or not title or (title, body) in seen:
            continue
        seen.add((title, body))
        facts = " · ".join(f"{k}: {meta[k]}" for k in
                           ("status", "confidence", "owner", "author", "last-reviewed") if k in meta)
        page("p:" + r["this"], title, top, content=(f"*{facts}*\n\n" if facts else "") + body)
        n += 1
    print(f"research: {n} documents")


# ---------------------------------------------------------------- logs


def logs():
    top = page("logs", "Logs", icon="📒", content="Agent sessions and work events.")
    sessions = database("sessions", "Agent sessions", parent=top, icon="🤖", properties=[
        {"type": "title", "name": "Task"},
        {"name": "Author", "type": "select"},
        {"name": "Project", "type": "select"},
        {"name": "Status", "type": "select"},
        {"name": "Started", "type": "date"},
        {"name": "Session", "type": "text"},
    ])
    for r in sorted(rows("agent-session"), key=lambda r: r["fields"].get("started-at") or ""):
        f = r["fields"]
        body = "\n\n".join(
            f"## {h}\n\n{f[k].strip()}" for h, k in
            (("Summary", "summary"), ("Learnings", "learnings"), ("Transcript", "transcript"))
            if (f.get(k) or "").strip())
        row("s:" + r["this"], sessions,
            f.get("task") or f"Session {(f.get('session-id') or '')[:8]}",
            {"Author": f.get("author"), "Project": f.get("project"), "Status": f.get("status"),
             "Started": day(f.get("started-at")), "Session": f.get("session-id")}, body)
    events = database("events", "Work log", parent=top, icon="🧾", properties=[
        {"type": "title", "name": "Event"},
        {"name": "Kind", "type": "select"},
        {"name": "Session", "type": "select"},
        {"name": "Time", "type": "text"},
        {"name": "Day", "type": "date"},
    ])
    ev = sorted(rows("work-event"), key=lambda r: r["fields"].get("time") or "")
    for r in ev:
        f = r["fields"]
        text = (f.get("body") or "").strip()
        row("e:" + r["this"], events, text.splitlines()[0][:90] if text else f.get("kind"),
            {"Kind": f.get("kind"), "Session": (f.get("session") or "")[:8],
             "Time": (f.get("time") or "")[:19].replace("T", " "), "Day": day(f.get("time"))},
            text)
    print(f"logs: {len(rows('agent-session'))} sessions, {len(ev)} events")


# ---------------------------------------------------------------- journal


def journal():
    db = database("journal", "Journal", icon="📓", properties=[
        {"type": "title", "name": "Entry"},
        {"name": "Date", "type": "date"},
    ], views=[("list", "Entries", lambda p: {"sorts": [{"property": p["Date"], "direction": "desc"}]})])
    ids = {}
    for r in rows("entry"):
        f = r["fields"]
        ids[r["this"]] = row("j:" + r["this"], db, f.get("title"),
                             {"Date": stamp_day(f.get("created"))}, f.get("body") or "")
    done = state.setdefault("comments", [])
    for c in sorted(rows("journal-comment"), key=lambda c: num(c["fields"].get("created")) or 0):
        f = c["fields"]
        if c["this"] in done or f.get("entry") not in ids:
            continue
        call("add_comment", target=ids[f["entry"]],
             text=f"{f.get('author') or 'someone'} ({stamp_day(f.get('created'))}): {f.get('body')}")
        done.append(c["this"])
        save_state()
    print(f"journal: {len(ids)} entries, {len(done)} comments")


# ---------------------------------------------------------------- planning


def planning():
    top = page("planning", "Planning", icon="🧭",
               content="Initiatives, projects, key results and team metrics.")
    status = {"name": "Status", "type": "select"}
    inits = database("initiatives", "Initiatives", parent=top, icon="🚩", properties=[
        {"type": "title", "name": "Initiative"}, status,
        {"name": "Quarter", "type": "text"}, {"name": "Target", "type": "date"}])
    notes = defaultdict(list)
    for n in rows("team-note"):
        notes[n["fields"].get("about")].append(n["fields"])

    def with_notes(entity, body=""):
        extra = "".join(f"\n- {stamp_day(n.get('created'))}: {n.get('body')}"
                        for n in sorted(notes.pop(entity, []), key=lambda n: num(n.get("created")) or 0))
        return body + (f"\n\n## Team notes\n{extra}" if extra else "")

    init_ids = {}
    for r in rows("initiative"):
        f = r["fields"]
        init_ids[r["this"]] = row("i:" + r["this"], inits, f.get("title"),
                                  {"Status": f.get("status"), "Quarter": f.get("quarter"),
                                   "Target": day(f.get("target"))}, with_notes(r["this"]))
    rel = {"name": "Initiative", "type": "relation", "relation": inits["id"]}
    projects = database("projects", "Projects", parent=top, icon="📌", properties=[
        {"type": "title", "name": "Project"}, status, {"name": "Target", "type": "date"}, rel],
        views=[("board", "By status", lambda p: {"group_by": p["Status"]})])
    for r in rows("project"):
        f = r["fields"]
        row("pr:" + r["this"], projects, f.get("title"),
            {"Status": f.get("status"), "Target": day(f.get("target")),
             "Initiative": [init_ids[f["initiative"]]] if f.get("initiative") in init_ids else []},
            with_notes(r["this"], f.get("description") or ""))
    krs = database("krs", "Key results", parent=top, icon="🎯", properties=[
        {"type": "title", "name": "Key result"}, {"name": "Done", "type": "checkbox"},
        {"name": "Current", "type": "text"}, rel])
    for r in rows("key-result"):
        f = r["fields"]
        row("k:" + r["this"], krs, f.get("title"),
            {"Done": str(f.get("done")).lower() == "true", "Current": f.get("current"),
             "Initiative": [init_ids[f["initiative"]]] if f.get("initiative") in init_ids else []})
    hn = sorted(rows("hypothesis-note"), key=lambda r: num(r["fields"].get("created")) or 0)
    page("hypnotes", "Hypothesis notes", top, content="\n\n".join(
        f"### {stamp_day(r['fields'].get('created'))}\n\n{r['fields'].get('body')}" for r in hn))
    metrics = database("metrics", "Daily metrics", parent=top, icon="📈", properties=[
        {"type": "title", "name": "Day"}, {"name": "Date", "type": "date"},
        {"name": "Users", "type": "number"}, {"name": "App loads", "type": "number"},
        {"name": "Site visitors", "type": "number"}, {"name": "Commits", "type": "number"}],
        views=[("calendar", "Calendar", lambda p: {"date_property": p["Date"]})])
    for r in rows("metric-day"):
        f = r["fields"]
        row("m:" + r["this"], metrics, f.get("day"),
            {"Date": day(f.get("day")), "Users": num(f.get("users")),
             "App loads": num(f.get("app-loads")), "Site visitors": num(f.get("site-visitors")),
             "Commits": num(f.get("commits"))})
    tm = rows("team-metric")
    page("teammetric", "Team metrics", top, content="\n".join(
        f"- **{r['fields'].get('key')}**: {r['fields'].get('value')} ({r['fields'].get('note')})" for r in tm))
    for r in rows("process-map"):
        f = r["fields"]
        page("pm:" + r["this"], f.get("title"), top, content=f.get("description") or "")
    left = [n for ns in notes.values() for n in ns]
    if left:
        page("teamnotes", "Other team notes", top, content="\n".join(
            f"- {stamp_day(n.get('created'))}: {n.get('body')}" for n in left))
    print(f"planning: {len(init_ids)} initiatives, {len(rows('project'))} projects, "
          f"{len(rows('key-result'))} key results, {len(hn)} hypothesis notes, "
          f"{len(rows('metric-day'))} metric days, {len(left)} unattached team notes")


# ---------------------------------------------------------------- team


def team():
    top = page("team", "Team", icon="👥", content="People, time off, skills, scripts and memos.")
    people = database("people", "People", parent=top, icon="🧑", properties=[
        {"type": "title", "name": "Name"}, {"name": "Role", "type": "select"}])
    pid = {did: row("pp:" + did, people, p["name"], {"Role": p["role"]}) for did, p in PEOPLE.items()}
    off = database("vacation", "Time off", parent=top, icon="🏝️", properties=[
        {"type": "title", "name": "Note"}, {"name": "Dates", "type": "date"},
        {"name": "Type", "type": "select"}, {"name": "Status", "type": "select"},
        {"name": "Person", "type": "relation", "relation": people["id"]}],
        views=[("calendar", "Calendar", lambda p: {"date_property": p["Dates"]})])
    for r in rows("vacation"):
        f = r["fields"]
        row("va:" + r["this"], off, f.get("note") or f.get("type"),
            {"Dates": {"start": f.get("start"), "end": f.get("end")}, "Type": f.get("type"),
             "Status": f.get("status"),
             "Person": [pid[f["person"]]] if f.get("person") in pid else []})
    skills = page("skills", "Skills", top, icon="🛠️",
                  content="Agent skills the team wrote down in Tonk.")
    for r in rows("skill"):
        f = r["fields"]
        page("sk:" + r["this"], f.get("title"), skills,
             content=strip_title(f.get("body") or "", f.get("title")))
    for r in rows("script"):
        f = r["fields"]
        page("sc:" + r["this"], f.get("name"), top, icon="📜",
             content=f"{f.get('note') or ''}\n\n```js\n{f.get('content') or ''}\n```")
    memos = database("memos", "Memos", parent=top, icon="💬", properties=[
        {"type": "title", "name": "Memo"}, {"name": "From", "type": "text"},
        {"name": "On", "type": "text"}, {"name": "At", "type": "text"}])
    for r in rows("memo"):
        f = r["fields"]
        body = f.get("body") or ""
        row("me:" + r["this"], memos, body.splitlines()[0][:90] if body else "Memo",
            {"From": str(f.get("author") or "").removeprefix("id:"),
             "On": str(f.get("on") or "").removeprefix("id:"),
             "At": (f.get("at") or "")[:16].replace("T", " ")}, body)
    print(f"team: {len(pid)} people, {len(rows('vacation'))} time off, {len(rows('skill'))} skills, "
          f"{len(rows('script'))} scripts, {len(rows('memo'))} memos")


# ---------------------------------------------------------------- tables

TABLE = re.compile(r"^\s*\|.*\|\s*\n\s*\|[\s:|-]+\|\s*$", re.M)


def retable():
    """Rewrite imported pages whose source has a markdown table, now that
    the workspace has table blocks. Page ids (and links, cards) stay."""
    made, n = state.get("made", {}), 0
    docs = {r["this"]: r["fields"].get("content") or "" for r in rows("file-doc")}
    names = {r["this"]: r["fields"]["name"]
             for r in json.load(open(EXPORT / "file-node.json"))["matches_after"][0]["results"]}
    for this, raw in docs.items():
        try:
            body = json.loads(raw).get("markdown") or ""
        except ValueError:
            body = raw
        if TABLE.search(body) and ("v:" + this) in made:
            call("replace_page_content", id=made["v:" + this], markdown=strip_title(body, names.get(this)))
            n += 1
    seen = set()
    for r in rows("prose"):
        text = (r["fields"].get("content") or "").strip()
        if not text or ("p:" + r["this"]) not in made:
            continue
        title, meta, body = parse_prose(text)
        if (title, body) in seen or not TABLE.search(body):
            seen.add((title, body))
            continue
        seen.add((title, body))
        facts = " · ".join(f"{k}: {meta[k]}" for k in
                           ("status", "confidence", "owner", "author", "last-reviewed") if k in meta)
        call("replace_page_content", id=made["p:" + r["this"]],
             markdown=(f"*{facts}*\n\n" if facts else "") + body)
        n += 1
    print(f"retable: {n} pages rewritten")


SECTIONS = {"issues": issues, "vault": vault, "research": research, "logs": logs,
            "journal": journal, "planning": planning, "team": team, "retable": retable}

for name in sys.argv[4:]:
    SECTIONS[name]()
