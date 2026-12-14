#!/bin/sh
# Event hook `worktree.removed`: drop the removed worktree's Phantom index
# from Phantom's data directory, using the key recorded when the worktree
# was created. Only the state file under HERDR_PLUGIN_STATE_DIR is touched
# besides Phantom's own data directory.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
if ! event_matches worktree.removed worktree_removed; then
    exit 0
fi
event_json=${HERDR_PLUGIN_EVENT_JSON:-}
path=$(json_get "$event_json" worktree.path)
if [ -z "$path" ]; then
    path=$(json_get "$event_json" workspace.worktree.checkout_path)
fi
state_dir=${HERDR_PLUGIN_STATE_DIR:-}
key=""
if [ -n "$state_dir" ] && [ -n "$path" ] && [ -f "$state_dir/worktrees.tsv" ]; then
    key=$(awk -F '\t' -v p="$path" '$1 == p { k = $2 } END { if (k != "") print k }' "$state_dir/worktrees.tsv")
fi
if [ -z "$key" ]; then
    printf '%s\n' "phantom: no recorded index for the removed worktree; nothing to remove" >&2
    exit 0
fi
code=0
"$(phantom_bin)" repos remove "$key" || code=$?
if [ "$code" -ne 0 ]; then
    printf '%s\n' "phantom: repos remove $key exited $code" >&2
fi
if [ -n "$state_dir" ] && [ -f "$state_dir/worktrees.tsv" ]; then
    tmp="$state_dir/worktrees.tsv.tmp"
    awk -F '\t' -v p="$path" '$1 != p' "$state_dir/worktrees.tsv" > "$tmp"
    mv "$tmp" "$state_dir/worktrees.tsv"
fi
exit 0
