#!/bin/sh
# Action `impact-selection`: what a change to the selected symbol name
# reaches. The selected text comes from HERDR_PLUGIN_CONTEXT_JSON.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
dir=$(require_workspace)
symbol=$(json_get "${HERDR_PLUGIN_CONTEXT_JSON:-}" selected_text)
symbol=$(printf '%s' "$symbol" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')
if [ -z "$symbol" ]; then
    printf '%s\n' "phantom: select a symbol name before running this action" >&2
    exit 1
fi
exec "$(phantom_bin)" impact "$symbol" --repo "$dir"
