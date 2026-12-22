#!/usr/bin/env bash
# Screen recording -> demo/demo.gif, at the recording's own pixel size.
#   demo/gif.sh recording.mov [fps] [lossy quality, 1-100]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
mov=$1 fps=${2:-20} lossy=${3:-70}
frames=$(mktemp -d)
trap 'rm -rf "$frames"' EXIT

# gifski shrinks to its own default size unless told the width and height.
nix-shell -p ffmpeg gifski --run "
  size=\$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0 '$mov') &&
  ffmpeg -loglevel error -i '$mov' -vf fps=$fps '$frames/%05d.png' &&
  gifski --quiet --fps $fps --width \${size%,*} --height \${size#*,} --quality 100 --lossy-quality $lossy \
    -o '$here/demo.gif' '$frames'/*.png
"
ls -lh "$here/demo.gif"
