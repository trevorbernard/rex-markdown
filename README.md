# rex-markdown

A markdown viewer that only renders markdown. It typesets the page itself
(Inter, JetBrains Mono, Noto Color Emoji) and draws it with the kitty
graphics protocol, so headings are big, prose is proportional, and tables,
task lists, alerts and images look like a document rather than a terminal.

Built for [Rex](https://www.superlogical.com/rex) and Claude Code, but it runs
in any terminal that speaks the kitty graphics protocol.

## Use

```sh
rex-markdown README.md        # view (also: rmd README.md, or `cat x.md | rmd`)
rex-markdown open plan.md     # show in a viewer pane beside this Rex pane, reused
```

Keys: `j`/`k` scroll, `space`/`b` page, `d`/`u` half page, `g`/`G` top/bottom,
`]`/`[` next/previous heading, `t` outline, `c`/`C` next/previous change,
`Esc` clear change marks, `y` copy the code block in view, `+`/`-`/`0` zoom,
`r` reload, `h` back, `q` quit. The mouse wheel scrolls; click a link to follow
it, or a code block to copy it (OSC 52, so it lands on the clipboard of the
machine running Rex).

**Outline.** A rail of short dashes at the right edge, one per heading (to H3),
marks where you are. Hover it to open the list of headings and click one to
jump; `t` opens it from the keyboard (`j`/`k`, `Enter`, `Esc`). The rail hides
when the pane is too narrow to fit it beside the text.

**Changes.** The file live-reloads. When an edit lands off screen the view
jumps to it, and every block changed since you last left the pane gets a bar in
the left gutter (a red tick where blocks were removed); the status line counts
them. `c`/`C` step through them and `Esc` clears them.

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
  beside the calling pane, and only splits once.
- **Action:** `rex/markdown.lua` adds *Open Markdown…* to the command palette,
  listing the markdown files under the focused pane's directory:

  ```lua
  -- init.lua
  dofile(os.getenv("HOME") .. "/.nix-profile/share/rex-markdown/markdown.lua")
  rex.bind("shift+cmd+m", "markdown_open")
  ```

## Claude Code

The plugin in `claude/` adds:

- a `PostToolUse` hook: markdown files Claude writes or edits (plans, docs)
  open in the viewer beside Claude's pane and update as Claude edits them;
- the `/md [file]` skill, to open a file, or Claude's own answer, rendered.

```sh
claude plugin marketplace add ~/code/rex-markdown
claude plugin install rex-markdown@rex-markdown
```

`rex-markdown` must be on `PATH`.

## Theme

By default the background is transparent, so the terminal's own background
(colour, opacity, image) shows through, and every colour is derived from the
terminal's foreground and background. Override any of it in
`~/.config/rex-markdown/config` (or `$REX_MARKDOWN_CONFIG`):

```ini
background = transparent    # or: terminal, #1e1e2e
foreground = #cdd6f4
heading = #f5e0dc
muted = #7f849c
link = #89b4fa
code = #fab387              # inline code text
code_background = #cdd6f414 # #rrggbbaa: alpha blends over the terminal
rule = #cdd6f433
quote = #cdd6f44d
font = Inter                # any installed family
mono_font = JetBrains Mono
scale = 1.0                 # text size
density = 1.0               # spacing: >1 tighter, <1 looser (0.5–2)
```

## Build

```sh
nix build                 # ./result/bin/rex-markdown
nix develop -c just dev   # fmt, clippy, tests
```

`--png out.png [--width N]` renders a file to an image, for checking output
without a terminal.
