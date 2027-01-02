#!/bin/sh
# Writes each document of the served standard library whole.
#
# In the sources a document names its scripts (`"@include ./tasks/render.js"`),
# and what a space or a profile starts from is several documents. Fetched as
# they stand they are hundreds of requests, one after another, before a new
# person sees anything. So the served `core.clj` and `profile.clj` hold all
# their documents, and every served document holds what it includes. What was
# put in is not served beside it. The style sheets of the views are one file,
# `every-view.css`, for the same reason.
#
# The result is byte for byte what `tonk_library::include` makes of the same
# documents, which the tool and the native worker do for themselves: a test in
# `rust/tonk-library` runs this script and compares.
#
# Usage: whole-library.sh DIRECTORY    (the library as copied to the dist)
set -eu
export LC_ALL=C

LIBRARY=${1:?usage: whole-library.sh DIRECTORY}
cd "$LIBRARY"

# What `tonk_library::SPACE` and `tonk_library::PROFILE` start with, how a page
# has a path, and what each has after its own first document.
PATHS="router.clj"
SPACE="core-elements.clj issue.clj tasks.clj views.clj"
PROFILE="profile-views.clj profile-elements.clj"

# The documents, joined by a line break, the paths first, as `$1`.
WHOLE=$(mktemp)
join() {
    served=$1
    shift
    # shellcheck disable=SC2086 # a list of names without spaces
    set -- $PATHS "$served" "$@"
    first=$1
    shift
    cat "$first" > "$WHOLE"
    for document in "$@"; do
        echo >> "$WHOLE"
        cat "$document" >> "$WHOLE"
    done
    cat "$WHOLE" > "$served"
}
# shellcheck disable=SC2086 # lists of names without spaces
join core.clj $SPACE
# shellcheck disable=SC2086
join profile.clj $PROFILE
# shellcheck disable=SC2086
rm $PATHS $SPACE $PROFILE

# The later sheet sets values over the one before it.
VIEWS="gooey/in-browser/hub.css profile-views.css views.css"
# shellcheck disable=SC2086
cat $VIEWS > every-view.css
# shellcheck disable=SC2086
rm $VIEWS

INCLUDED=$(mktemp)
trap 'rm -f "$INCLUDED" "$WHOLE"' EXIT

# A text literal escapes the quote and the backslash, and nothing else.
put_in() {
    awk -v included="$INCLUDED" '
        /^[ \t]*;/ { print; next }
        {
            rest = $0
            while (match(rest, /"@include \.\/[^"]*"/)) {
                printf "%s\"", substr(rest, 1, RSTART - 1)
                file = substr(rest, RSTART + 12, RLENGTH - 13)
                if (file !~ /^[A-Za-z0-9_.\/-]+$/ || file ~ /\.\./) {
                    print "whole-library: cannot include " file > "/dev/stderr"
                    exit 1
                }
                fflush()
                if (system("sed -e \"s/[\\\\\\\\\\\"]/\\\\\\\\&/g\" \"" file "\"") != 0) exit 1
                print file >> included
                printf "\""
                rest = substr(rest, RSTART + RLENGTH)
            }
            print rest
        }
    ' "$1"
}

for document in *.clj language/*.clj; do
    grep -q '"@include ' "$document" || continue
    put_in "$document" > "$WHOLE"
    cat "$WHOLE" > "$document"
done

sort -u "$INCLUDED" | while IFS= read -r file; do
    rm "$file"
done
