#!/usr/bin/env bash
# Known-good targeted edit: find the existing habit by its name, then
# write the new one, which replaces it.
set -euo pipefail
TONK="${TONK:?}"

"$TONK" eval -c '(concept :habit/name :the bench.habit/name :as text)
(select (?habit :habit/name "Inbox zero"))'

"$TONK" eval -c '(concept :habit/name :the bench.habit/name :as text)
(assert (id:inbox :habit/name "Inbox Zero — daily"))'

"$TONK" status
