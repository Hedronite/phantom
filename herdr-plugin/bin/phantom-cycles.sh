#!/bin/sh
# Action `cycles`: modules or symbols that depend on each other in a cycle.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
. "$here/lib.sh"
dir=$(require_workspace)
exec "$(phantom_bin)" cycles --repo "$dir"
