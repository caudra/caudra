# What a skill hands back in Caudra

The knowledge-work skills hand back more than a chat reply: a brief, a dashboard, a workbook, a draft. This page says what each becomes in Caudra.

## A page beside the chat

A skill that calls for an artifact, a page, or a view the user opens beside the chat and comes back to gets an HTML page:

- When the `render` module of the `code` tool is available, publish it with `await render.html(html, { title })`. It shows in the Artifacts panel of the web UI, and the TUI links a local preview. Publishing again under the same `title` makes a new version of the same page, which is how a page is updated in place on a later run. Check how it looks with `render.screenshot` and `view_image` before you reply.
- Otherwise, write the page as an `.html` file with `file_write`, in the folder the user named or the project, and give the user its path. A later run rewrites the same file.

`help("render")` says when the module is available. A page runs scripts but cannot fetch, so put the data in the page. Never put a secret in it.

A page the skill would present as slides is the same: one HTML page with a section per slide, unless the user asks for a slide file.

## A chart or table in the reply

When an answer rests on a trend, a ranking, or rows the user will want to sort, show it in the reply with the `render` module. It shows in the web UI just before the reply, beside any page the skill keeps rather than instead of it.

- `await render.chart({ title, type, rows, x, y })` draws a `"line"`, `"bar"`, or `"scatter"` chart. `rows` is an array of objects, one per row. `x` names the field for the horizontal axis, and `y` names one field or an array of fields.
- `await render.table({ title, rows, columns })` shows rows the user can sort and filter.

Never drop rows to fit. When the data is too large for a table, aggregate it first, or build a workbook with `sheet`. `help("render")` lists the other options.

## A workbook

Build and edit `.xlsx` workbooks with the `sheet` module of the `code` tool: `sheet.create`, `sheet.write` with formulas, then `sheet.read` to check the computed values and `errors`. `help("sheet")` has the rest. Formulas stay live, so a total the user can audit is a formula, not a typed number.

## A document

Write a Markdown document with `file_write`. For `.docx`, `.pptx`, or `.pdf`, use what this machine has: check with `await host.environment()` in `code`, then convert or generate it through `shell`, such as with `pandoc` or a Python library that is installed. Never install software without asking. When nothing can produce the format, write Markdown and say so.

## The reply

The reply stays short: what matters most, and where the page, workbook, or document is. Do not redraw the page's tables inside the reply.

## The next step

When a skill offers a follow-on skill, name the command the user sends for it, such as `/knowledge-work:sales-call-summary`, or ask with `question` and load the skill when the user picks it.
