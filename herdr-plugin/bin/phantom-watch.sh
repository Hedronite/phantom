#!/bin/sh
# Pane `watch`: keep the workspace index fresh while you work.
#
# `phantom-fractal watch` holds the writer lock for its whole life. When
# another writer already holds it the binary exits 4 (`lock_held`); that is
# not an error for this pane, which then has nothing to watch, so it says
# so on stderr and exits 0 without starting a second watcher.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
dir=$(require_workspace)
code=0
"$(phantom_bin)" watch --repo "$dir" || code=$?
if [ "$code" -eq 4 ]; then
    printf '%s\n' "phantom: another writer holds the index lock; nothing to watch here" >&2
    exit 0
fi
exit "$code"
