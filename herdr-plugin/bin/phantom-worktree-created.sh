#!/bin/sh
# Event hook `worktree.created`: index the new worktree in Phantom's data
# directory and record its index key in HERDR_PLUGIN_STATE_DIR.
#
# Herdr calls the hook with the dotted event name in HERDR_PLUGIN_EVENT and
# the payload in HERDR_PLUGIN_EVENT_JSON, whose own `type` is underscored
# (worktree_created). The worktree path is `worktree.path` in that payload.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
if ! event_matches worktree.created worktree_created; then
    exit 0
fi
event_json=${HERDR_PLUGIN_EVENT_JSON:-}
path=$(json_get "$event_json" worktree.path)
if [ -z "$path" ]; then
    path=$(json_get "$event_json" workspace.worktree.checkout_path)
fi
if [ -z "$path" ] || [ ! -d "$path" ]; then
    printf '%s\n' "phantom: worktree.created named no existing worktree directory; nothing indexed" >&2
    exit 0
fi
"$(phantom_bin)" index "$path"
key=$(json_get "$("$(phantom_bin)" status --repo "$path")" data.key)
state_dir=${HERDR_PLUGIN_STATE_DIR:-}
if [ -n "$state_dir" ] && [ -n "$key" ]; then
    mkdir -p "$state_dir"
    record="$state_dir/worktrees.tsv"
    touch "$record"
    line=$(printf '%s\t%s' "$path" "$key")
    if ! grep -F -x -q -- "$line" "$record"; then
        printf '%s\n' "$line" >> "$record"
    fi
fi
