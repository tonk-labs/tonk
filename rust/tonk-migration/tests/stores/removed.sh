#!/bin/bash
# removed.sh TONK: writes the space `removed` with the released tonk 0.9.5 in
# $HOME. A person took away on `main` the rule of the command `feed`; the
# branch that is made of the version before has it. Its files are packed as
# those of `garden.sh` are.
set -e
cd "$(dirname "$0")"
"$1" space new removed
for file in garden garden-facts removed; do "$1" --space removed eval "$PWD/$file.yaml"; done
version=$("$1" --space removed log | sed -n '2s/ .*//p')
"$1" --space removed eval "$PWD/removed-since.yaml"
"$1" --space removed restore --revision "$version" --json
"$1" --space removed branch
