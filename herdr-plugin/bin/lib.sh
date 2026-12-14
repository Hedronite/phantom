# Shared helpers for the Phantom Herdr plugin wrappers.
#
# Every wrapper runs the canonical `phantom-fractal` binary from PATH (or
# PHANTOM_FRACTAL_BIN when a caller sets it) and never a bare `fract`.
# Nothing here sends input to a pane, and nothing writes into the plugin
# directory: durable state lives in HERDR_PLUGIN_STATE_DIR and indexes live
# in Phantom's own data directory (PHANTOM_FRACTAL_DATA when set).

# phantom_bin prints the binary every wrapper runs.
phantom_bin() {
    printf '%s\n' "${PHANTOM_FRACTAL_BIN:-phantom-fractal}"
}

# json_get JSON KEY prints the string at dotted KEY inside JSON, or nothing
# when the key is absent or not a string. jq is used when present, then
# python3, then a sed fallback for flat fields.
json_get() {
    json=$1
    key=$2
    if [ -z "$json" ] || [ -z "$key" ]; then
        return 0
    fi
    if command -v jq >/dev/null 2>&1; then
        printf '%s' "$json" |
            jq -r --arg k "$key" '(try getpath($k | split(".")) catch null) // "" | if type == "string" then . else "" end' 2>/dev/null || true
        return 0
    fi
    if command -v python3 >/dev/null 2>&1; then
        printf '%s' "$json" |
            python3 -c 'import json, sys

value = json.load(sys.stdin)
for part in sys.argv[1].split("."):
    value = value.get(part) if isinstance(value, dict) else None
sys.stdout.write(value if isinstance(value, str) else "")' "$key" 2>/dev/null || true
        return 0
    fi
    leaf=${key##*.}
    printf '%s' "$json" |
        sed -n 's/.*"'"$leaf"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' 2>/dev/null || true
}

# workspace_dir prints the tree an action runs against: the workspace
# directory, else the focused pane's directory, else the worktree checkout,
# each read from HERDR_PLUGIN_CONTEXT_JSON.
workspace_dir() {
    context=${HERDR_PLUGIN_CONTEXT_JSON:-}
    dir=$(json_get "$context" workspace_cwd)
    if [ -z "$dir" ]; then
        dir=$(json_get "$context" focused_pane_cwd)
    fi
    if [ -z "$dir" ]; then
        dir=$(json_get "$context" worktree.checkout_path)
    fi
    printf '%s' "$dir"
}

# require_workspace prints the workspace directory, or exits 1 with a
# one-line message when the context names none that exists.
require_workspace() {
    dir=$(workspace_dir)
    if [ -z "$dir" ] || [ ! -d "$dir" ]; then
        printf '%s\n' "phantom: no workspace directory in HERDR_PLUGIN_CONTEXT_JSON" >&2
        exit 1
    fi
    printf '%s' "$dir"
}

# event_matches DOTTED UNDERSCORED is true when HERDR_PLUGIN_EVENT (when
# set) is DOTTED and the payload's `type` (when set) is UNDERSCORED, so a
# hook invoked for another event does nothing.
event_matches() {
    dotted=$1
    underscored=$2
    event=${HERDR_PLUGIN_EVENT:-}
    if [ -n "$event" ] && [ "$event" != "$dotted" ]; then
        return 1
    fi
    kind=$(json_get "${HERDR_PLUGIN_EVENT_JSON:-}" type)
    if [ -n "$kind" ] && [ "$kind" != "$underscored" ]; then
        return 1
    fi
    return 0
}
