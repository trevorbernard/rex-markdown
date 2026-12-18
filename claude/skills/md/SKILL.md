---
name: md
description: Show a markdown file rendered in a Rex viewer pane beside Claude. Use when the user asks to view, preview, open or read a markdown file (plan, README, notes, docs) or to see an answer rendered.
argument-hint: "[file]"
allowed-tools: Bash(rex-markdown open:*)
---

Run `rex-markdown open <file>` with Bash.

- No file named: open the most relevant markdown file from this conversation, such as the plan or doc just written.
- To show your own answer rendered: write it to `${TMPDIR:-/tmp}/claude-md/<short-name>.md`, then open that file.
- It needs a Rex pane (`REX_BLOCK` set). If it fails for that reason, say so in one line.

One viewer pane per Claude pane is reused, and it live-reloads. Markdown files you write or edit open there automatically, so don't open them again after an edit.

Reply with one short line. Viewer keys, if asked: j/k scroll, space/b page, g/G top/bottom, +/- zoom, click links, h back, q quit.
