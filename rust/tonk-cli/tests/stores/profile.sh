#!/bin/bash
# profile.sh TONK: writes the profile of `profile.json.zst` with the released
# tonk 0.9.5 in $HOME, by making its first space. The store is what is under
# $HOME/.local/share/dialog then.
set -e
"$1" space new garden
