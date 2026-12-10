#!/usr/bin/env bash
# Copies the form editors of the browser app into the web console.
#
# The two apps are separate Vite projects with their own dependencies, and the
# console is embedded into the executable, so each keeps its own copy of the
# editor sources. The copies must stay the same: a test in each app fails when
# they differ. Edit the files under web/, then run this script.
#
#   scripts/sync_editors.sh            copy web/ -> frontend/
#   scripts/sync_editors.sh --reverse  copy frontend/ -> web/
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
from="$root/web/src"
to="$root/frontend/src"
if [[ "${1:-}" == "--reverse" ]]; then
  from="$root/frontend/src"
  to="$root/web/src"
fi

rm -rf "$to/editors"
mkdir -p "$to/editors" "$to/state"
cp -R "$from/editors/." "$to/editors/"
cp "$from/state/mapEdit.ts" "$to/state/mapEdit.ts"
echo "Copied $from/editors and state/mapEdit.ts to $to"
