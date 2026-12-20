# rex-markdown

A markdown viewer that only renders markdown. It typesets the page itself
(Inter, JetBrains Mono, Noto Color Emoji) and draws it with the kitty
graphics protocol, so headings are big, prose is proportional, and tables,
task lists, alerts and images look like a document rather than a terminal.

![Scrolling a document, opening the outline, and an edit typing itself in](demo/demo.gif)

Fenced code tagged `rust`, `sh`/`bash`, `python`, `js`/`javascript`, `ts`/`typescript`,
`tsx`, `json`, `yaml`, `toml`, `lua` or `nix` is
syntax highlighted (tree-sitter) in the theme's colours.

Images are local files: PNG, JPEG, GIF, WebP and SVG. SVGs scale with the
text size and set their text in the viewer's fonts. Remote URLs aren't
fetched; they show their alt text.

Built for [Rex](https://www.superlogical.com/rex) and Claude Code. It needs a
terminal that implements the kitty graphics protocol (Rex, kitty, Ghostty);
it doesn't work through tmux.

## Install

`nix build` only builds `./result`. The Claude Code hook, `/md` and the Rex
action all run `rex-markdown` from `PATH`, so install it:

```sh
nix profile install ~/code/rex-markdown
```

or, in a NixOS or nix-darwin flake, add it as an input and to
`environment.systemPackages`, and link its `share` files so Rex can load
the Lua integration:

```nix
inputs.rex-markdown.url = "github:trevorbernard/rex-markdown";
# in a module:
environment.systemPackages = [ inputs.rex-markdown.packages.${pkgs.system}.default ];
environment.pathsToLink = [ "/share/rex-markdown" ];
```

The package also provides `rmd`, a short alias.

## Use

```sh
rex-markdown README.md        # view (also: rmd README.md, or `cat x.md | rmd`)
rex-markdown open plan.md     # in Rex: show it in a viewer pane beside this one
```

| Key | Action |
| --- | --- |
| `j` / `k`, ↑ / ↓, mouse wheel | scroll (the wheel moves one row per step) |
| ← / →, sideways wheel, shift+wheel | scroll a wide code block sideways (the one under the pointer, or the first in view) |
| `space` / `b`, PgDn / PgUp | page down / up |
| `d` / `u` | half page |
| `g` / `G`, Home / End | top / bottom |
| `]` / `[` | next / previous heading |
| `t` | outline (`j`/`k`, `Enter` to jump, `Esc` to close) |
| `c` / `C` | next / previous change |
| `Esc` | clear change marks |
| `y` | copy the first code block in view |
| `w` | toggle full / fixed width |
| `+` or `=` / `-` / `0` | zoom in / out / reset |
| `r` | reload |
| `h`, Backspace | back, after following a link |
| `q` | quit |

Click a link to follow it, or a code block to copy it. Copying uses OSC 52,
so the text lands on the clipboard of the machine running the Rex app.

**Outline.** A rail of short dashes at the right edge, one per heading (to
H3), marks where you are. Hover it to open the list of headings and click one
to jump. The rail hides when the pane is too narrow to fit it beside the
text; `t` still opens the list.

**Changes.** The file live-reloads the moment it is saved (inotify on Linux;
elsewhere it is checked every 250 ms), and only the strips of the page that
changed are re-sent. When an edit lands off screen the view jumps to it, and
the edited text types itself in, left to right, like a streamed reply;
`animate = false` turns that off. Each top-level block (a paragraph, a whole list, a code
block) that changed since you last left the pane gets a bar in the left
gutter, and a red tick marks where blocks were removed. The status line
counts them. If you never focus the pane, as when Claude edits a plan beside
you, marks keep accumulating until you press `Esc`.

## Rex integration

- **Program status (OSC 7501):** when the file changes while the pane isn't
  focused, the tab shows it as done ("Updated plan.md") until you look.
- **Program resume (OSC 7577):** after a Rex restart the viewer comes back on
  the same file and scroll position. Allow it with the rule in
  `rex/markdown.lua`.
- **Links** open on the machine running the Rex app (`rex open`), so they work
  from a remote server too. Relative `.md` links open in the viewer; `#anchors`
  scroll.
- **One viewer per pane:** `rex-markdown open` reuses the viewer it started
  beside the calling pane, and only splits once. It only works inside a Rex
  pane.
- **Action:** `rex/markdown.lua` adds *Open Markdown…* to the command palette,
  listing the markdown files under the focused pane's directory, and the
  resume rule. Load it from `~/.config/rex/init.lua`; the path depends on how
  you installed:

  ```lua
  -- nix profile install:
  dofile(os.getenv("HOME") .. "/.nix-profile/share/rex-markdown/markdown.lua")
  -- NixOS / nix-darwin with pathsToLink (see Install):
  -- dofile("/run/current-system/sw/share/rex-markdown/markdown.lua")
  rex.bind("shift+cmd+m", "markdown_open")
  ```

  Then `rex config reload`, and check it with `rex config check`.

## Claude Code

The plugin in `claude/` adds:

- a `PostToolUse` hook: markdown files Claude writes or edits (plans, docs)
  open in the viewer beside Claude's pane and update as Claude edits them.
  Outside Rex it does nothing;
- the `/md [file]` skill, to open a file, or Claude's own answer, rendered.

```sh
claude plugin marketplace add trevorbernard/rex-markdown
claude plugin install rex-markdown@rex-markdown
```

## Theme

The default theme is Catppuccin Macchiato, drawn on a transparent background
so the terminal's own background (colour, opacity, image) shows through.
Configure it in `~/.config/rex-markdown/config` (or `$REX_MARKDOWN_CONFIG`):

```ini
theme = catppuccin-macchiato # also: catppuccin-latte, -frappe, -mocha (or just
                             # latte, frappe, macchiato, mocha), claude-light,
                             # claude-dark, or terminal
background = transparent    # or: theme (its base colour), terminal, #24273a
# any colour of the theme can be overridden:
foreground = #cad3f5
heading = #cad3f5
muted = #939ab7
link = #8aadf4
code = #f5a97f              # inline code text (default: the foreground)
code_background = #cad3f514 # #rrggbbaa: alpha blends over the background
rule = #cad3f533
quote = #cad3f54d
font = Inter                # body face
heading_font = Literata     # heading face (default: the body face)
heading_weight = semibold   # H1–H3: regular, medium, semibold, bold or 100–900
mono_font = JetBrains Mono
scale = 1.0                 # text size
density = 1.0               # spacing: >1 tighter, <1 looser (0.5–2)
width = full                # or: fixed (a 68-character column), or a column of N characters
animate = true              # type edited text in after a reload
```

A transparent background turns opaque on its own when the theme and the
terminal disagree (a light theme on a dark terminal, or the reverse), so text
stays readable.

`claude-dark` is Claude Code's dark theme: your terminal's background and text,
with Claude Code's grey, blue (also for inline code) and orange. `claude-light`
follows Claude Docs (ivory and ink) and draws its own page (`background =
theme`) unless told otherwise. Both set Literata headings at regular weight and
`density = 0.8`, unless the config sets `heading_font`, `heading_weight` or
`density` itself.

`theme = terminal` derives every colour from the terminal's own foreground and
background instead, so the page matches any terminal theme, light or dark.
Alerts and removal marks use the theme's blue, green, mauve, yellow and red.

`font`, `heading_font` and `mono_font` take any installed family. A family that isn't
bundled makes the viewer load the system's fonts, which adds roughly 170 ms
to startup.

## Build

```sh
nix build                 # ./result/bin/rex-markdown
nix develop -c just dev   # fmt, clippy, tests
```

`--png out.png [--width N]` renders a file to an image, for checking output
without a terminal.
