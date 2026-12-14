#!/bin/sh
# Action `status`: whether the workspace index is stale, and why.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
dir=$(require_workspace)
exec "$(phantom_bin)" status --repo "$dir"
