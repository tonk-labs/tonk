#!/bin/bash
# table.sh TONK LIBRARY: writes the space `table` with the released tonk 0.9.5
# in $HOME. Three components of its library, in the directory LIBRARY, are put
# in by hand, as the guide of that release says: no install is recorded.
# `table.json.zst` is made of it as tonk-migration's `garden.json.zst` is of
# its own.
set -e
cd "$(dirname "$0")"
"$1" space new table
for component in table issue tasks; do "$1" --space table eval "$2/$component.yaml"; done
"$1" --space table eval "$PWD/table.yaml"
