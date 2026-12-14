#!/bin/sh
# Action `diff-impact`: what the work-tree diff changes and what depends on it.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
dir=$(require_workspace)
exec "$(phantom_bin)" impact --diff --repo "$dir"
