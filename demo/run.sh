#!/usr/bin/env bash
# Plays the demo in a new Rex pane, for screen recording.
#   demo/run.sh [--tab] [rex-markdown binary]
# DEMO_SCALE sets the text size (default 1), on top of your own config.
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
conf=${REX_MARKDOWN_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/rex-markdown/config}
{ cat "$conf" 2>/dev/null || true; echo "scale = ${DEMO_SCALE:-1}"; } > "$work/config"

block=$(rex "${place[@]}" --json --label rex-markdown --env "REX_MARKDOWN_CONFIG=$work/config" -- "$bin" "$doc" | jq -r '.block_ids[0]')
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

wheel 12
sleep 0.9
wheel 12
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
Claude writes a plan here while you read it. Every save lands on the page within a frame or two, the new text types itself in like a streamed reply, and the view follows the edit, so you never lose your place or have to hunt for what moved.\
'
sleep 1.6
save '/^- \[x\] Reload the moment/i\
1. **Diff** the top-level blocks of the old and new source, so an edit to one paragraph never disturbs its neighbours.\
2. **Lay out** the page again, but keep every tile whose pixels came out the same as before.\
3. **Reveal** the rows that changed, left to right, and draw a bar beside each changed block.\
'
sleep 1.6
wheel 6
sleep 0.6
save 's/^- \[ \] Type the new text/- [x] Type the new text/'
sleep 0.9
save 's/^- \[ \] Mark what changed/- [x] Mark what changed/'
sleep 2.5
