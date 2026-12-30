#!/usr/bin/env bash
# Plumbing check: canned book-club build (no interview). Set
# BENCH_SCRIPTED_INTERVIEW=1 to also exercise one ask-user round trip
# (spends one small claude call).
set -euo pipefail
TONK="${TONK:?}"

if [ -n "${BENCH_SCRIPTED_INTERVIEW:-}" ]; then
  RUN_DIR="${RUN_DIR:?}"
  # Scripted runs execute in run.sh's own shell (unlike the episode,
  # whose PATH is assembled by episode.sh), so $RUN_DIR/bin is never
  # added to PATH here — call the installed bridge by absolute path.
  "$RUN_DIR/bin/ask-user" "Quick check: do you want to track who attends each meeting?"
  cat "$RUN_DIR/interview.log"
fi

"$TONK" eval -c '
(concept :meeting/date :the bench.meeting/date :as text @description "Meeting date (YYYY-MM-DD)")
(concept :meeting/book :the bench.meeting/book :as text @description "Book discussed")
(concept :meeting-view/directory :the bench.meeting.date.view/directory :as {:html any})

(assert (id:meeting-1 :meeting/date "2026-07-01" :meeting/book "The Overstory"))

(view/html (bench:meetings :meeting-view/directory ?view)
  (?meeting :meeting/date ?date :meeting/book ?book)
  (?view = [:div ... (distinct [:div {:class "meeting"} ?date " — " ?book])]))
'
"$TONK" status
