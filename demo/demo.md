# Markdown, typeset in your terminal

**rex-markdown** lays the page out itself and draws it with the *kitty graphics protocol*: proportional type, real headings, tables and images, in a pane beside your work. Edit the file and the page [updates as you save](#live-reload) ✨

![The pipeline: markdown, layout, raster, kitty graphics](pipeline.svg)

## Code

Fenced code is highlighted with tree-sitter in the theme's colours, and a click copies it.

```rust
/// Rasterize only the strips that changed since the last frame.
fn redraw(layout: &Layout, tiles: &mut [Tile]) -> usize {
    tiles
        .iter_mut()
        .filter(|tile| tile.hash != layout.hash(tile.strip))
        .map(|tile| tile.upload(layout.draw(tile.strip)))
        .count()
}
```

## Tables

| Key | Action | Notes |
| --- | --- | ---: |
| `j` / `k` | scroll | wheel works too |
| `t` | outline | jump to any heading |
| `c` / `C` | next / previous change | after a reload |
| `+` / `-` | zoom | SVGs follow |

> [!TIP]
> Wide code blocks scroll sideways on their own. They are never wrapped or shrunk.

## Live reload

The viewer watches the file. Only the strips of the page that changed are sent again, and each changed block gets a bar in the gutter.

- [x] Reload the moment the file is saved
- [x] Jump to an edit that lands off screen
- [ ] Type the new text in, like a streamed reply
- [ ] Mark what changed since you last looked

## Themes

Catppuccin by default, on a transparent background so the terminal shows through. `theme = terminal` derives every colour from the terminal's own.
