# CLAUDE.md

Markdown viewer: markdown → own layout → raster → kitty graphics. Rust, single binary.

## Pipeline

- `doc.rs` — pulldown-cmark events → `Block` tree. Tight list items become paragraphs; images are split out after their paragraph; top-level blocks keep their source byte offset (used to scroll to the first change on reload).
- `layout.rs` — `Fonts` (bundled font dir from `REX_MARKDOWN_FONTS`, runtime env or baked in at compile time; else system fonts) and `layout()`: blocks → positioned `Item`s (cosmic-text `Buffer`s, rects, lines, images) filling the pane less margins for the change bars and rail by default, or (`width = fixed`, `width = N`, or `w`) in a centred column at a 68ch measure from shaped body advances. Body size is normalised to Inter's x-height and code to the body x-height, so other faces set at a matching size; top-level code and tables may break out to 1.45× it. Headings get size-based negative tracking and balanced wraps; paragraphs avoid a lone last word; dark pages get slightly more leading/tracking; list bullets are drawn shapes centred on the x-height; table cells and ordered markers use tabular figures. Inline code bg and link hit boxes come from glyph `metadata` (1 = code, 2+n = link n). `Layout::draw` rasterizes only items intersecting a strip.
- `outline.rs` — the heading rail (dashes at the right edge) and its hover/`t` panel: two overlay kitty images (z=1) re-uploaded only when their `Drawn` key changes; hover comes from any-motion mouse tracking (1003), and motion only redraws when the outline state changes.
- `diff.rs` — LCS over top-level block sources (trimmed) → `Changes` (changed blocks, removal points). The viewer diffs against a baseline taken at load, on FocusOut and on `Esc`; `Layout::set_marks` draws the gutter bars in a layer replaced without relayout.
- `canvas.rs` — straight-alpha RGBA strip with AA rounded rects/strokes/lines and "over" compositing. Transparent by default.
- `theme.rs` — `Config` (key = value file) → `Theme`: a named palette (Catppuccin flavours; default Macchiato) or `terminal` (derived from the OSC 10/11 colours), then per-key overrides. Fills are fg at low alpha so they suit any background.
- `kitty.rs` — transmit (f=32, zlib, 4096-byte chunks, q=2), place with source rect, unplace, free.
- `viewer.rs` — event loop. Document split into 512px tiles, uploaded lazily (visible first, then ±2 viewports prefetched, freed beyond 4). Scrolling only re-places tiles (same image+placement id moves it) inside synchronized update. Resizes (SIGWINCH wakes the poll) re-place the old tiles at once, shifted so the column stays centred; after 60ms of stable size it relayouts only if the column or used breakout width changed (else the tiles stay). Replaced tiles are freed in the same synchronized frame that places the new ones. Never send ED (`2J`) once images exist: Rex frees the image data on it. Placements use q=1 so the terminal reports ENOENT for a lost image; the viewer then forgets that tile and re-uploads it on the next frame. Polls file mtime and the `--follow` control file every 250ms.
- `term.rs` — raw /dev/tty, winsize (cell px from TIOCGWINSZ, else CSI 16 t), OSC 10/11 colour query terminated by DA1, key/mouse/focus parsing.
- `rex.rs` — OSC 7501 status, OSC 7577 resume (sha256(body:token)), `rex open` for links, `open` subcommand (control files in `$XDG_RUNTIME_DIR/rex-markdown/<REX_BLOCK>.{target,pid,lock}`; spawns `rex split` once), `claude-hook`.

## Integration files

- `claude/` — Claude Code plugin (hook + `/md` skill); `.claude-plugin/marketplace.json` at the root points at it.
- `rex/markdown.lua` — Rex action `markdown_open` and the resume trust rule.
- `nix/fonts.nix` — the bundled font dir.

## Commands

`nix develop -c just dev` (fmt, clippy -D warnings, nextest). `--png out.png FILE` renders without a terminal; use it to check visual changes.
