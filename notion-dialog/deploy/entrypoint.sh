#!/bin/sh
set -eu
: "${PUBLIC_URL:?the Worker sets PUBLIC_URL}"
exec notion-dialog --data /data --port 8080 --listen 0.0.0.0 \
  --web /app/web --public-url "$PUBLIC_URL" --owner Reviewer
