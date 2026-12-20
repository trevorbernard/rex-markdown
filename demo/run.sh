#!/usr/bin/env bash
# Plays the demo in a new Rex pane, for screen recording.
#   demo/run.sh [--tab] [rex-markdown binary]
# Splits the current pane (or opens a tab with --tab), runs the viewer on a
# scratch copy of demo.md, then scrolls, opens the outline and edits the copy.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
place=(split)
if [ "${1:-}" = --tab ]; then
  place=(run)
  shift
fi
bin=${1:-rex-markdown}

work=$(mktemp -d)
cp "$here/demo.md" "$here/pipeline.svg" "$work/"
doc=$work/demo.md

block=$(rex "${place[@]}" --json --label rex-markdown -- "$bin" "$doc" | jq -r '.block_ids[0]')
trap 'rex send -b "$block" q 2>/dev/null || true; rex focus "${REX_BLOCK:-}" 2>/dev/null || true; rm -rf "$work"' EXIT

key() { rex send -b "$block" "$1"; }
wheel() {
  for _ in $(seq "$1"); do
    key $'\e[<65;5;5M'
    sleep 0.04
  done
}
# Rename-save, like an editor: the viewer never sees a half-written file.
save() { sed "$1" "$doc" > "$doc.tmp" && mv "$doc.tmp" "$doc"; }

sleep "${DEMO_LEAD:-3}"

wheel 14
sleep 0.9
wheel 14
sleep 1.2

key t
sleep 0.9
for _ in 1 2 3 4; do
  key k
  sleep 0.22
done
sleep 0.4
key $'\r'
sleep 1.2

save '/^- \[x\] Reload the moment/i\
Claude writes a plan here while you read it: every save lands on the page within a frame or two, and you never lose your place.\
'
sleep 2.2
save 's/^- \[ \] Type the new text/- [x] Type the new text/'
sleep 0.9
save 's/^- \[ \] Mark what changed/- [x] Mark what changed/'
sleep 2.5
