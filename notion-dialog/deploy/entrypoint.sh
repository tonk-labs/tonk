#!/bin/sh
set -eu
: "${PUBLIC_URL:?the Worker sets PUBLIC_URL}"
# The Worker also sets NOTION_DIALOG_MIRROR_KEY and NOTION_DIALOG_RESTORE:
# the server waits for its Durable Object to restore /data before opening
# it (see server/src/mirror.rs).
exec notion-dialog --data /data --port 8080 --listen 0.0.0.0 \
  --web /app/web --public-url "$PUBLIC_URL" --owner "${OWNER_NAME:-Reviewer}"
