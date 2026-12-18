# What a skill hands back in Caudra

Follow the user's requested format first. If you cannot produce it, explain why and ask before substituting another format. Otherwise choose by what the reader will do next. A short answer can stay in chat.

## Editable diagrams

Use Mermaid for a simple diagram in Markdown. When the reader will rearrange an architecture map, domain model, process diagram or storyboard, use `drawing` in `code` and deliver an editable Excalidraw file (`.excalidraw`). Keep labels, shapes and arrows editable. Read `help("drawing")` for the available operations. For an interactive visual in the reply, use `render` instead.

## A page beside the chat

For an interactive dashboard or a self-contained page, read `help("render")` in `code` first:

- When the `render` module of the `code` tool is available, publish it with `await render.html(html, { title })`. It shows in the Artifacts panel of the web UI, and the TUI links a local preview. Publishing again under the same `title` makes a new version of the same page, which is how a page is updated in place on a later run. Check how it looks with `render.screenshot` and `view_image` before you reply.
- Otherwise, write the page as an `.html` file with `file_write`, in the folder the user named or the project, and give the user its path. A later run rewrites the same file.

`help("render")` says when the module is available. A page runs scripts but cannot fetch, so put the data in the page. Never put a secret in it.

## Presentations and illustrations

For a presentation, load `slide-decks` with the `skill` tool. Follow it for editable Excalidraw slides, speaker notes, progressive reveals and PDF export. Check the slide order and previews. Keep the `.excalidraw` deck alongside the PDF. A static export does not replace the live reveals.

Use `render.svg` for an inline illustration. For requested artwork, read `help("image")` before `image.generate`. Label generated illustrations. Never use them as evidence.

## A chart or table in the reply

When an answer rests on a trend, a ranking, or rows the user will want to sort, show it in the reply with the `render` module. It shows in the web UI just before the reply, beside any page the skill keeps rather than instead of it.

- `await render.chart({ title, type, rows, x, y })` draws a `"line"`, `"bar"`, or `"scatter"` chart. `rows` is an array of objects, one per row. `x` names the field for the horizontal axis, and `y` names one field or an array of fields.
- `await render.table({ title, rows, columns })` shows rows the user can sort and filter.

Never drop rows to fit. When the data is too large for a table, aggregate it first, or build a workbook with `sheet`. `help("render")` lists the other options.

## A workbook

Build and edit `.xlsx` workbooks with the `sheet` module of the `code` tool: `sheet.create`, `sheet.write` with formulas, then `sheet.read` to check the computed values and `errors`. `help("sheet")` has the rest. Formulas stay live, so a total the user can audit is a formula, not a typed number.

## A document

Keep a working draft in Markdown. For a polished report, proposal, letter, RFC or printable document, load `typst` with the `skill` tool. Keep the editable `.typ` source alongside its PDF. Verify that `typst.compile` succeeded and inspect `typst.preview` pages for clipping, broken tables and bad page breaks. Fix the source and verify again before delivery.

Read Office originals with `docs.read`, including comments or tracked changes when relevant. `docs.convert` converts to Markdown or PDF. Inspect existing PDFs with `pdf.render` and compare revisions with `pdf.diff`.

For an explicit `.docx` or `.pptx` deliverable, check `host.environment()` and use a suitable installed writer if available. Reopen the result and check it. Ask before installing software. If the requested format is unavailable, explain the limit and offer an alternative by its actual format. Keep originals intact.

## A sourced report

Link each finding to its source and location. Separate observations, inferences and conflicts. When a project keeps evidence in a `.cgraph`, use `graph.open`, `graph.claims` and `graph.evidence` to check the record. For authorized updates, use `graph.propose` and check `graph.queue`. Leave disputed claims for review. A queued proposal is not an accepted fact. Keep citations in the report even when the reader cannot open the graph.

## The reply

The reply stays short: what matters most, and where the page, workbook, or document is. Do not redraw the page's tables inside the reply.

## The next step

When a skill offers a follow-on skill, name the command the user sends for it, such as `/knowledge-work:sales-call-summary`, or ask with `question` and load the skill when the user picks it.
