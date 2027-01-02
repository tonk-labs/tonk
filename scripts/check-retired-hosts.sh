#!/usr/bin/env bash
# Refuses a deployment address that was replaced, wherever it is written.
# A new test or document copies the address its neighbours use, so one that
# is left behind spreads.
set -euo pipefail

root=${1:-.}

if [[ ! -d "$root" ]]; then
  echo "check-retired-hosts: root is not a directory: $root" >&2
  exit 2
fi

# The dots are escaped, so this line doesn't match itself. A longer name that
# ends the same way (the account service's) is another host.
retired='(^|[^A-Za-z0-9.-])staging\.tonk\.xyz'
current='tonk.spot'

set +e
matches=$(
  cd "$root" &&
    rg --line-number --with-filename --no-heading --color never \
      --hidden --ignore-case \
      --glob '!**/.git/**' \
      --glob '!**/target/**' \
      --glob '!**/node_modules/**' \
      --glob '!**/result/**' \
      "$retired" .
)
status=$?
set -e

case "$status" in
0)
  echo "Staging's old address found. Staging is https://$current:" >&2
  printf '%s\n' "$matches" >&2
  exit 1
  ;;
1)
  exit 0
  ;;
*)
  echo "check-retired-hosts: rg failed with status $status" >&2
  exit "$status"
  ;;
esac
