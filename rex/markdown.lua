-- rex-markdown integration for Rex. Load it from init.lua:
--
--   dofile("/path/to/rex-markdown/share/rex-markdown/markdown.lua")
--   rex.bind("shift+cmd+m", "markdown_open")

local function open(ctx, path)
  local r, err = rex.exec.session({ "rex-markdown", "open", path }, {
    block = ctx.block_id,
    env = { REX_BLOCK = ctx.block_id },
  })
  if r == nil then error(err, 0) end
  if not r.ok then error(r.output, 0) end
end

local find = [[find . \( -name node_modules -o -name .git -o -name target \) -prune -o -type f \( -name '*.md' -o -name '*.markdown' \) -print | sed 's|^\./||' | sort | head -2000]]

rex.action{
  name = "markdown_open",
  title = "Open Markdown…",
  description = "Show a markdown file from the focused pane's directory in a viewer beside it",
  category = "Markdown",
  keywords = "md preview readme viewer",
  args = { path = "string?" },
  run = function(ctx, args)
    if args.path then
      return open(ctx, args.path)
    end
    local r, err = rex.exec.session({ "sh", "-c", find }, { block = ctx.block_id, timeout = 5 })
    if r == nil then error(err, 0) end
    local items = {}
    for line in r.output:gmatch("[^\r\n]+") do
      items[#items + 1] = line
    end
    if #items == 0 then error("no markdown files under this directory", 0) end
    local pick = rex.ui.pick{ title = "Open Markdown", items = items }
    if pick ~= nil then open(ctx, pick) end
  end,
}

-- Let Rex bring viewers back, at the same scroll position, after a restart.
rex.set("resume.trust.rex_markdown", {
  command = { "rex-markdown", rex.match.under("~") },
  flags = {
    ["--at"] = { "keep", values = 1 },
    ["--follow"] = { "keep", values = 1 },
  },
})
