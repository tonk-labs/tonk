#!/usr/bin/env bash
# Render the agent-invite prompt exactly as the product would: take the text
# the "copy prompt" button copies out of the views of the library
# (:agent-invite-view/ui in views.clj) and fill it from a real minted invite.
# Copy edits there are automatically under test — there is no frozen prompt.
#
# Usage: prompt.sh --invite-url <url> --name <label>
# Env: ROOT
set -euo pipefail

ROOT="${ROOT:?}"
VIEWS="$ROOT/rust/tonk-core/assets/library/views.clj"
INVITE_URL="" NAME="bench"
while [ $# -gt 0 ]; do
  case "$1" in
    --invite-url) [ $# -ge 2 ] || { echo "prompt: --invite-url requires a value" >&2; exit 2; }; INVITE_URL="$2"; shift ;;
    --name) [ $# -ge 2 ] || { echo "prompt: --name requires a value" >&2; exit 2; }; NAME="$2"; shift ;;
    *) echo "prompt: unknown flag $1" >&2; exit 2 ;;
  esac
  shift
done
[ -n "$INVITE_URL" ] || { echo "prompt: --invite-url required" >&2; exit 2; }

INVITE_URL="$INVITE_URL" NAME="$NAME" python3 - "$VIEWS" <<'PY'
import os, re, sys

views = sys.argv[1]
text = open(views, encoding="utf-8").read()
# The button's value: a vector of strings and of the variables put between them.
STRING = r'"(?:[^"\\]|\\.)*"'
button = re.search(
    r"\[:wa-copy-button \{[^\[]*:value \[((?:\s*(?:" + STRING + r"|\?[\w-]+))+)\s*\]", text
)
if not button:
    sys.exit(f"prompt: no text of the copy button in {views}: did the view change shape?")
known = {"?name": os.environ["NAME"], "?link": os.environ["INVITE_URL"]}
escapes = {"n": "\n", "t": "\t", "r": "\r"}
prompt = ""
for part in re.findall(STRING + r"|\?[\w-]+", button.group(1)):
    if part.startswith("?"):
        # A silently wrong prompt poisons runs.
        if part not in known:
            sys.exit(f"prompt: the view fills in {part}, which this script does not know")
        prompt += known[part]
    else:
        prompt += re.sub(r"\\(.)", lambda m: escapes.get(m[1], m[1]), part[1:-1], flags=re.S)
if "@tonk/cli join" not in prompt:
    sys.exit("prompt: no 'npx @tonk/cli join' in the rendered prompt")
print(prompt)
PY
