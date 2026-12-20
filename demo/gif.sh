#!/usr/bin/env bash
# Screen recording -> demo/demo.gif.
#   demo/gif.sh recording.mov [width] [fps]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
mov=$1 width=${2:-900} fps=${3:-20}
frames=$(mktemp -d)
trap 'rm -rf "$frames"' EXIT

nix-shell -p ffmpeg gifski --run "
  ffmpeg -loglevel error -i '$mov' -vf fps=$fps '$frames/%05d.png' &&
  gifski --quiet --fps $fps --width $width --quality 90 -o '$here/demo.gif' '$frames'/*.png
"
ls -lh "$here/demo.gif"
