#!/usr/bin/env bash
# Known-good tonk sequence for the smoke scenario.
# Runs inside $RUN_DIR/site with TONK set to the release binary.
# Declares the note's relations (title, body), asserts two instances,
# and a view of them.
set -euo pipefail

TONK="${TONK:?TONK must be set to the tonk binary path}"

# Step 1: declare the schema and assert the instances in one eval.
"$TONK" eval -c '
(concept :note/title :the bench.note/title :as text @description "The note title")
(concept :note/body :the bench.note/body :as text @description "The note body")

(assert (id:hello :note/title "Hello" :note/body "First note from the bench harness."))
(assert (id:world :note/title "World" :note/body "Second note."))
'

# Step 2: a view of the notes. It is drawn for whatever has a title and
# a body, and `bench.note/title` is the model that shows it.
"$TONK" eval -c '
(concept :note/title :the bench.note/title :as text)
(concept :note/body :the bench.note/body :as text)
(concept :note-view/directory :the bench.note.title.view/directory :as {:html any})

(view/html (bench:notes :note-view/directory ?view)
  (?note :note/title ?title :note/body ?body)
  (?view = [:div ... (distinct [:article [:h2 ?title] [:p ?body]])]))
'

"$TONK" status
