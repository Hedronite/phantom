#!/bin/sh
# Action `map`: a ranked map of the workspace within a token budget.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
dir=$(require_workspace)
exec "$(phantom_bin)" map --budget 2000 --repo "$dir"
