#!/bin/bash
# table.sh TONK LIBRARY: writes the space `table` with the released tonk 0.9.5
# in $HOME. The `table.yaml` of its library, in the directory LIBRARY, is put in
# by hand, as the guide of that release says: no install is recorded.
# `table.json.zst` is made of it as tonk-migration's `garden.json.zst` is of
# its own.
set -e
cd "$(dirname "$0")"
"$1" space new table
"$1" --space table eval "$2/table.yaml"
"$1" --space table eval "$PWD/table.yaml"
