#!/bin/bash
# several.sh TONK: writes the space `several` with the released tonk 0.9.6 in
# $HOME: a rule that saves the names of all friends under a field of one.
# There `introduce!: { person: p:1 }` saves "Bob" and "Cyd" and shows "Cyd".
# `several.json.zst` is made of it as `garden.json.zst` is of its own.
set -e
cd "$(dirname "$0")"
"$1" space new several
for file in several several-facts; do "$1" --space several eval "$PWD/$file.yaml"; done
