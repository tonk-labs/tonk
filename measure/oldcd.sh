# end the leftover browser drivers of my own runs: orphaned, not paused, log in my folder
for d in /proc/[0-9]*; do p=${d#/proc/}; [ "$(cat $d/comm 2>/dev/null)" = chromedriver ] || continue; a=$(tr '\0' ' ' < $d/cmdline); case "$a" in *425172827067*) ;; *) continue;; esac; set -- $(sed 's/.*) //' $d/stat); [ "$2" = 1 ] && [ "$1" != T ] && kill $p; done
