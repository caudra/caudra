---
title: "Previews and artifacts"
description: "Viewers for images, PDFs, HTML pages, workbooks, drawings, and media, inline visuals in chat, and the Artifacts panel."
---

Open media in [chat](#media-in-the-conversation), [Files](/docs/serve/files/), or [Artifacts](#artifacts) to preview it.

## Images

Click an image thumbnail in the main chat, a subagent conversation, or a side question to open the viewer.

| Control | Action |
| --- | --- |
| Zoom controls, mouse wheel, or pinch | Zoom. Drag a zoomed image to pan. |
| Arrow keys or image buttons | Move between session images. On touch screens, drag an unzoomed image sideways to slide the next image into view. |
| `Download`, `Copy image` | Save the image or copy it if the browser supports image clipboard writes. |
| `Escape` | Close the viewer and return focus to the thumbnail. |

## PDFs

Open a stored [PDF attachment](/docs/serve/composer/#composer) to select text, zoom, or download. Pages scroll in one column. The page number follows the page that fills most of the view.

| Control | Action |
| --- | --- |
| Arrows, page number, or thumbnails | Go to a page. For multiple pages the thumbnail strip opens automatically at 640 pixels wide and 480 pixels tall or larger. It starts closed on phones. The viewer remembers your choice. |
| Magnifier or `Mod+F` with viewer focus | Open `Find in PDF` to highlight and count matches. |
| `Enter`, `Shift+Enter`, `Escape` | Go to the next or previous match, or close the search bar. |
| `Print current page` | Print the numbered page. |

In `Files`, you can also [annotate PDF pages](/docs/serve/files/#pdf-notes).

## Tables and Markdown

CSV and TSV previews show a fixed header and row count. Quoted fields stay in one cell even with separators or newlines. A preview reads at most 2 MiB and shows up to 10,000 data rows and 128 columns, and the toolbar says when it reaches a limit.

Markdown previews show the whole file with chat formatting, highlighted code, math, and sanitized diagrams.

- The outline button lists headings beside a wide preview or in a popover on narrow screens. `#` links jump to GitHub-style heading anchors.
- Relative images load from the Markdown file's folder. In a workbench tab, relative file links open another tab. Web images appear as links until you allow [remote content](#remote-content).
- GitHub's HTML allow-list excludes scripts, styles, frames, and event handlers.

## HTML files

Worktree `.html` and `.htm` files open as live pages with scripts enabled. Preview only files you would open in your browser.

The preview address grants access to the worktree's HTML, CSS, JavaScript, images, fonts, and media to anyone who can reach `caudra serve`. Access lasts until 15 minutes after closing the preview. Scripts can read the address and send it elsewhere by navigating their own frame. Even with [remote content](#remote-content) blocked, hostile scripts can contact servers through methods such as WebRTC.

| Page action | Behavior |
| --- | --- |
| Load relative stylesheets, scripts, images, or fonts | Read from the worktree. Dot files and folders such as `.env` and `.git` stay blocked even through symlinks. Unsupported resources such as JSON and plain text also stay blocked. |
| Follow a link | Websites open in a new browser tab, worktree HTML in the frame, and other worktree files in workbench tabs. |
| Run scripts or open windows | The page and its windows stay in a sandbox isolated from Caudra storage, device token, and API. Fetch, XHR, WebSocket, and form submissions are blocked. |

Use the toolbar to reload, fit the pane, set the frame to 1280, 768, or 390 pixels wide, enter fullscreen, open a browser tab, or download the file. Agent reads and writes also show the page in chat cards and `Artifacts`. On phones, use `Tap to interact` in the card.

## Remote content

Previews block web images, stylesheets, scripts, fonts, and frames by default because loading them tells remote servers you opened the file. The bar counts blocked items and names their servers.

| Control | Effect |
| --- | --- |
| `Load remote content` | Allow this view only. A toolbar shield indicates remote loading. |
| `Always for this file` | Remember permission on the worktree's server by absolute path. Linked HTML files need their own permission. A repository cannot authorize itself. |
| `Block again` | Block remote content and forget permission. |

HTML loads directly from the web. Its scripts still cannot use fetch, XHR, or WebSocket.

A Markdown preview loads each web image through `caudra serve`, so the image's server sees `caudra serve` rather than your browser. The server connects to the image's server directly, without a configured proxy, and fetches only from public addresses. If the server sits behind a proxy it cannot bypass, web images in Markdown do not load.

The server accepts PNG, JPEG, GIF, WebP, AVIF, and other raster images up to 10 MiB each, never SVG, and gives each 10 seconds.

## SVG, audio, and video

SVG previews preserve inline styles and embedded stylesheets while blocking scripts and external resources. Zoom or reload in the isolated viewer. Edit the original text in `Source` and save before previewing. `Download` saves the original file.

Play or seek through audio and video of any size in place. Playback resumes at the same position after access expires and renews. Downloads allow stored media up to 64 MiB and worktree files of any size. In `Files`, [annotate an interval](/docs/serve/files/#audio-and-video-notes).

## Workbooks

An `.xlsx` workbook opens in IronCalc, the engine the `code` tool's `sheet` module computes with, so formulas show the values the agent read. [Workbook diffs](/docs/serve/changes/#workbook-diffs) compare versions. `.ods` files have no viewer.

| Control | Action |
| --- | --- |
| Tabs below the grid | Switch sheets. |
| Arrow keys | Move the selection. The bar above the grid shows the cell's formula or value. |
| `F2`, double-click, or click the formula bar | Edit a formula. Colored boxes identify referenced cells and ranges on this sheet. In read-only views, select the formula cell to see the boxes. |

The toolbar names the parts of the file that IronCalc leaves out, such as charts and pivot tables. A workbook past one of these limits does not open. The error names the limit, unless the system ends the computation first.

| Limit | Maximum |
| --- | --- |
| File size | 8 MiB |
| Computation on the server | 30 seconds and 1 GiB of memory |
| Formula (Excel's limits) | 8,192 characters and 64 nested levels |

A save can write a formula longer than it was in the file, as when it quotes a sheet name. When a save would write one past 8,192 characters, the workbook still opens and stays editable. A notice names that formula, and saves fail until you shorten it.

### Workbook and drawing cards

A `sheet` card previews up to 20 rows and 8 columns from the top left of the affected sheet with its own row numbers and column letters. The preview stays visible while the workbook loads.

- `Open in Artifacts` on a `sheet` or `drawing` card opens the version the call read or wrote. A stored version opens while a session refers to it. Until the session saves the call, such as while the `code` snippet that made it still runs, the card and the viewer read the file instead, and only while the file still holds that version.
- `Retry` reloads after an error.
- If a call edits a file it read earlier, the card shows the first three changes and counts the rest. The lines match the diff's [Summary](/docs/serve/changes/#drawing-and-workbook-summaries).

### Save workbook and drawing edits

A workbook in the worktree opens for editing in a `Files` tab, and in `Artifacts` while the panel follows the latest version of a workbook in the session's worktree. Workbook and [drawing](#drawings) edits save to the file one second after the last edit, and when you close the view. Opening and closing a drawing without editing writes nothing.

```mermaid
stateDiagram-v2
  state "Unsaved edits" as Draft
  state "Saving…" as Saving
  state "Not saved" as Failed
  Draft --> Saving : pause or close
  Saving --> Saved : success
  Saving --> Failed : error
  Failed --> Saving : Retry
  Saved --> Draft : edit again
```

The workbook toolbar shows save status and failure reasons. Choose `Retry` to save again. Prompts to any session wait for pending saves and remain unsent after a failed workbook save. Leaving the page with unsaved edits asks first.

- A workbook changed elsewhere reloads at the same sheet and cell if you have no edits. Your own saves do not reload it.
- If another program changes the file on disk before the view saves your edits, the view stops saving and keeps them. `Save as copy` writes them to a new file beside the original, under an unused name such as `budget (copy).xlsx`, which you can change. The view then shows the original as it is on disk, and `Open` in the confirmation opens the copy. `Reload` asks first, then replaces your edits with the file on disk.
- If the file refuses the edits on close, or the save fails, the page says so and keeps them until the page reloads. The file's next view then offers `Save as copy` and `Discard`, which asks first and leaves the file as it is.

### When an agent edits a workbook or drawing

`Agent is editing` makes the view read-only while the agent writes a `code` snippet that edits the file or a `sheet` or `drawing` call writes it. `Stop` ends that turn.

- The view saves the edits you entered first, so the call works on them. A workbook view drops any text you were still typing in a cell. Once the call ends, the workbook reloads and you can edit again.
- The drawing editor merges each version such a call writes, once, and shows what the agent added, changed, or removed while keeping the edits you made since. Undo and redo skip the agent's changes. The editor saves after a merge only when you had unsaved edits. When the file later goes back to a version the editor already merged, or to one an agent wrote before you opened the drawing, the editor treats it as another program's change.
- If the new drawing cannot open, the editor closes with a reason and retains [unsaved edits](#save-workbook-and-drawing-edits).

After a session uses `sheet` or `drawing` on a file, its next turn receives your changed cells or added, changed, and removed elements if permission rules allow reading without asking. A turn starts with at most five such workbooks and says how many more changed, and a later turn reports those.

### Read-only workbooks

The toolbar explains why you cannot edit a workbook.

| Reason | Details |
| --- | --- |
| A phone, an earlier version, or the version a chat card opened | `Show latest` returns to the newest version. A phone view stays read-only. |
| Features that IronCalc leaves out, such as charts, tables, filters, or data validation | A save would drop them. A save also drops print and page settings, headers and footers, page breaks, tab colors, zoom, and outline grouping, but these leave the view editable. |
| `Read-only copy` | A formula nests deeper than 400 levels, counting each operator as one level and each function call as eight, or a `LAMBDA` calls itself. A sum of more than about 400 terms nests that deep. The copy offers no way to save, and the server refuses a save over the file. The `sheet` module still edits the file in full. |

In a read-only copy, the cells of such formulas hold the values the server computed, the copy leaves out such defined names and conditional formats, and a notice names up to five of them. When the copy still holds such formulas after that, every cell holds its value and the copy has no formulas. When you type, paste, or name such a formula, the viewer refuses it, says why, and offers to copy it.

If the engine stops anyway, only that view stops. Its toolbar says `Engine stopped`, edits it had not saved are lost, and `Reload` opens the file again on a new engine.

- For a week, a view of the version that stopped the engine shows `Open anyway` in place of the grid, so a page reload does not stop it again. A changed file opens as usual. A version that was open in a tab the browser froze or discarded in the background can also show `Open anyway`.
- If the browser keeps the page from writing to its storage, the view says so, and a version that crashes the tab opens again without asking.

### Review and revert workbook changes

`Changes` beside the grid or below it in narrow views lists one turn's edits with the session and time.

| Version | Turn shown |
| --- | --- |
| Current file | Latest write by the open session. If none, the most recent write among other sessions loaded on this page. |
| Stored version | The turn up to the call that produced this version. |

Each changed cell appears once, with what the turn found in it and what it left, and the value before and after where a formula's value changed. The list leaves out a cell the turn put back as it found it, and counts the cells whose formatting alone changed in one line per sheet. It names up to 200 cells and counts the rest. Select a row to select its cells in the grid.

In a view of the file on disk, `Revert these changes` asks first, then writes back the version the turn started from, and the view reloads. If the file changes while the revert runs, Caudra writes nothing and says so. The button is unavailable in these cases, and the list says why below it:

- You are on a phone, edits remain unsaved, or an agent is writing the file.
- The file no longer holds the version the turn left, or something else changed the file between the turn's writes.
- The turn created the file, or the version the turn started from is over 8 MiB.

### Send workbook cells and notes

Choose `Add selection to` with a [session title](/docs/serve/composer/#add-to-a-session) in the toolbar, including on phones. Edits save first. A failed save prevents adding cells and explains why.

- The text names the file and range, then lists each nonempty cell's input and any different displayed value. Caudra quotes text from the file and tells the model to treat it as data. Past 400 cells or 8 KiB, the text counts the cells it left out and names the `sheet.read` call that reads them.
- In `Files`, choose `Add note` for selected cells. Like [image notes](/docs/serve/files/#image-notes), notes save to a notes file beside the workbook, such as `budget.xlsx.caudra.json`. They leave the workbook unchanged and need only a writable worktree, so a read-only view such as a phone's takes them too.
- Each note names its range, and `Select` selects that range in the grid. When the workbook changed after the notes were made, a line below them says so. `Add notes to` with a session title adds the notes in words to that session. The agent sees notes only when you add them.

## Drawings

A worktree `.excalidraw` file opens in Excalidraw in a `Files` tab. The agent creates and edits drawings through the `code` tool's `drawing` module. See [saving edits](#save-workbook-and-drawing-edits) and [agent edits](#when-an-agent-edits-a-workbook-or-drawing).

| View | What opens |
| --- | --- |
| Stored version in `Artifacts`, read-only file, web UI on a phone, or tab with unsaved text edits | A picture with zoom controls. Text draws in Excalidraw's own fonts, which Caudra serves itself, so a drawing never loads anything from another site. Chinese, Japanese, and Korean text uses the system's fonts. |
| `Source` or phone app | Drawing text. Save text edits to see them in the picture. |
| `drawing` call card | A picture of the [call's version](#workbook-and-drawing-cards), framed by `cameraUpdate` if supplied. `Retry` works on the card or in the viewer. |
| While the model writes `drawing.add` or `drawing.create` | A gray preview of complete elements written as plain values. Variables, functions, and spreads prevent the preview. Running or canceling clears it. No changes reach the file before execution. |

The editor omits open, export, share, library, web embeds, Mermaid, and AI tools. Links open in a new tab, and links to the docs open in the `Docs` panel. A link the page may not open, such as one to Caudra's own API, opens nothing.

### Add images to a drawing

Use the image tool, paste, or drop PNG, JPEG, GIF, or WebP files. The contents must match the claimed type regardless of filename. Images save inside the drawing for Excalidraw and Obsidian.

- Excalidraw shrinks files to 1,440 pixels on the longest side when possible and refuses images over 4 MiB. Images pasted with elements keep their size and must include the actual file under the same limit, not a link.
- A notice explains skipped images that cannot load or would make the drawing too large to preview. Closing the tab before an image finishes adding leaves it out.
- Drops accept image files only. A PNG containing an Excalidraw drawing adds an image without replacing the open drawing.
- Plain text and spreadsheets paste as in Excalidraw. Web embeds, AI frames, and HTML containing web images cannot paste.

### Send a drawing to a session

Drawing actions save edits first and attach a PNG as [Artifacts](#artifacts) does.

| Control | Attachment |
| --- | --- |
| `Add to` with a session title in the toolbar or `Add to session` in the tab menu | The drawing and a note naming the file so the agent can read and edit it |
| `Add selection` in the toolbar or selected shapes' context menu | Only the selected shapes, with IDs, types, positions, sizes, and labels up to 200 shapes and 8 KiB. Labels are quoted as data. The agent can use IDs with `drawing.update` and `drawing.delete`. |
| `Add slide` | The slide and a note naming the frame and visible shapes by ID as for `Add selection` |

### Present and export slides

Choose `Present` for a drawing with at least one frame to fill the page with one frame per slide. This works in the editor, pictures, stored versions, and on phones. See [Presentations](/docs/presentations/) for keys, steps, speaker notes, presenter view, and ink.

- Numbered names such as `1 Intro` and `2. Goals` come first in numeric order. Other frames follow top to bottom, then left to right. Naming frames preserves Excalidraw and Obsidian compatibility.
- Slides clip at the frame edge. They include shapes in that frame and overlapping unframed shapes, excluding other frames' shapes.
- [Picture limits](#drawing-picture-limits) apply per slide. You can present a deck too large for one picture. Oversized slides show the reason instead.

Use `Export` beside `Present` or in the presentation's top bar for [PDFs, handouts with notes, or PNGs](/docs/presentations/#export). Without a project browser, PDF options open your browser's print dialog. The agent can use `drawing.export` for the same files or `drawing.render` for slide PNGs to inspect.

### Drawing picture limits

The toolbar says when a drawing is read-only and why. A stored version is read-only, and so is a file that the `drawing` module refuses to edit, such as one with arrow bindings from another Excalidraw version. The picture draws some parts as empty boxes, plain frames, or shortened names. The toolbar names them, the card names them along the bottom of its picture, and a drawing with any of them is read-only.

| Picture | Cause |
| --- | --- |
| Empty embed | Web embeds never load their pages. |
| Empty image | The file does not hold the image itself, the image is not a whole PNG, JPEG, GIF, or WebP file, or the browser fails to decode or load it. |
| Empty oversized image | The image is over 16 megapixels, or would bring the drawing's images over 32 megapixels together. A GIF, or an animated PNG or WebP, counts as large as its frames reach. |
| Plain frame | AI frame |
| Shortened name | A frame's name is wider than the frame. |

An animated image shows its first frame. A drawing over 16 MiB does not open, and the limit counts the file as saved, indentation included. A file that cannot draw whole shows as text, up to its first 2 MiB, with the reason, and its card shows the reason in place of a picture. When an element is at fault, the reason names it.

| Area | Shows as text when |
| --- | --- |
| File | It is not an Excalidraw drawing. The `drawing` module refuses it because it starts with a byte order mark, nests lists and objects more than 127 levels deep, holds a lone surrogate escape such as `\ud800` without its pair, or holds a number too large for a 64-bit float such as `1e309`. It uses `$serde_json::private::RawValue` as an object key, written plainly or with escapes. |
| Elements | It has over 20,000 elements, or element types that Caudra's Excalidraw version does not know. An element is past the viewer's limits, such as a position beyond ±100,000, a text over 64 KiB, or a fractional `index` over 300 characters. A field has the wrong type or is out of range, such as an `opacity` over 100 or an unknown arrowhead. |
| Labels and scale | Caudra's Excalidraw version would leave out an element or draw it differently from the file: a second label in one shape, a label linked to its shape in one direction only, a shape that lists its label twice among its bound elements and first as an arrow, or a `scale` other than `[1, 1]` on an element other than an image. Caudra's Excalidraw version fails to draw it, even in part. |
| Combining marks | A text, a frame's name, or an embed's link stacks more than 4 combining marks on one letter. Accented Latin, Vietnamese, Hebrew, Arabic, Thai, Devanagari, and Tibetan text opens. In an embed's link, character references such as `&#769;` count as the marks they write, and control characters between marks do not split them. |
| Drawing time | Caudra estimates that it takes too long to draw. The reason names what costs the most, such as fill patterns or text. |

The number of elements alone does not decide drawing time. As a guide, a diagram of 5,000 labelled shapes joined by bound arrows opens, and the same diagram grown to 6,000 elements does not. The cost rises with hachure, cross-hatch, and zigzag fills on large hand-drawn shapes, dense or wide lines and their roughness, freehand strokes whose ends meet or that cross themselves, elbow arrows past a few dozen points, very large rounded rectangles and diamonds, ellipses with a visible stroke or a solid fill, stacked sticky notes, web embeds, and text with many different characters that Caudra's fonts lack.

## Media in the conversation

Conversation rows use the same viewers as `Files` and include previewable files the agent reads or writes. A row for a file shows the file as it is now in the session's worktree, not the version the agent read or wrote. Media no longer referenced by the session says `No longer available`.

HTML results run inline near the visible part of chat and unload when you scroll far away.

| Control | Action |
| --- | --- |
| Bottom-right corner | Drag to resize the frame. |
| Toolbar | Reload, view source, copy a link, or open in `Artifacts` or a new tab. |
| `Enter fullscreen` | Fill the screen. Use `Escape` or `Exit fullscreen` to leave. |
| `Tap to interact`, `Scroll chat` | On phones, direct touch input to the frame or back to chat. Viewers fill the screen. |

### Inline visuals

An inline visual is an SVG, chart, table, or HTML page that the agent publishes from the [render module](#the-render-module) with `display: "inline"`. It shows as a card after the turn's work and just before the reply, or at the end of the turn when the turn has no reply.

- Cards keep the order in which the agent published them. When the agent publishes a visual of the same kind under the same title again in one turn, the card shows only the newest version. Earlier turns keep their own.
- The tool call card links to the visual instead of showing a second live copy.
- A card loads when it comes near the visible part of chat. It shows the title, and controls to expand the visual, download it, and retry after an error. Expanding opens that exact version in [Artifacts](#artifacts).

| Visual | In the card |
| --- | --- |
| SVG | Keeps its own proportions, fits the chat width, and stops at a height based on the window. Zoom controls enlarge it, and a zoomed SVG scrolls inside the card. Scripts and outside resources stay blocked, as in [SVG previews](#svg-audio-and-video). |
| Chart | Shows the values under the pointer, a tap, or the keyboard focus. `View as table` shows the same rows as a table. |
| Table | Sorts by any column. A table longer than one page adds a filter with a row count, and splits the rows into pages. A wide table scrolls sideways inside the card. |
| HTML page | Runs like other HTML results, with the [theme and size messages](#theme-and-size-messages). |

## Artifacts

`Artifacts` is a gallery of the pages, images, documents, and other previewable files in one session. The tab opens on the gallery, with a picture of each artifact and the newest change first. Select an artifact to open it in the panel.

| Control | Action |
| --- | --- |
| `Made`, `Attached`, `Viewed` | Choose what the gallery shows. `Made` is what the agent created or changed, `Attached` is what you sent, and `Viewed` is what the agent only read or looked at. The gallery starts with `Viewed` off. |
| `Grid`, `List` | Show large pictures or a compact list. The browser remembers your choice. |
| `Search artifacts` | Find an artifact by title. The box appears when the session has more than 12 artifacts. |

A PDF shows its first page, and an HTML page runs in its picture while it is in view. Audio and video show an icon.

An open artifact has these controls:

| Control | Action |
| --- | --- |
| `All artifacts` | Return to the gallery at the same place, with the same filters. |
| `Version` | Choose among `render` results sharing a title, `sheet` versions of one workbook, or `drawing` versions of one drawing. SVGs group apart from HTML pages, charts, and tables. Untitled results stand alone. Project files show only their current contents. |
| `Show latest` | Return to the newest version and follow it. `Open in Artifacts` on a chat card opens the card's version instead. |
| `Previous artifact`, `Next artifact` | Move through the artifacts that the gallery's filters show. |
| `Fullscreen` | Fill the page. `Left` and `Right` move between artifacts, `Home` and `End` go to the first and last, and `Escape` returns to the panel. The keys do nothing while the focus is in a page, a text field, a workbook, or a media player. |
| `Add to` with a [session title](/docs/serve/composer/#add-to-a-session) | Add an image, the text of a page, SVG, table, or Markdown file, or workbook card cells as tab-separated text. The picker suggests the session whose chat showed the artifact, marked `Made this`. |
| `More actions` > `Download` | Save the artifact. An SVG from `render.svg` saves as the same standalone `.svg` file. |
| `More actions` > `Save to project` | Choose a worktree path for a page, image, SVG, PDF, drawing, audio, or video. Missing folders are created. If a file is already there, Caudra asks before replacing it. The limit is 16 MiB for drawings and 8 MiB otherwise. |

A drawing attaches as a PNG in light colors, at most 1,568 pixels on its longest side and never larger than the drawing itself. While the picture is over 5 MiB, Caudra draws it smaller. A notice, attachment tooltip, and note to the model identify empty boxes, plain frames, and shortened frame names.

### Open new artifacts automatically

A finished result that the agent makes during a turn opens in `Artifacts` beside the chat. Finished results are pages from `render.html` and anything else published with `display: "artifact"`, generated images, PDFs compiled with Typst, and new workbooks and drawings. To disable this in the current browser, open `Settings` > `Preferences` and turn off `Open finished artifacts beside the chat`.

- Other files the agent makes or changes add to a count on the right panel button and the `Artifacts` tab. The button then opens `Artifacts`, and the gallery marks what is new. Files that the agent only reads or looks at do neither.
- The panel stays closed on phones, while another panel or a dialog is open, and in a session where you closed `Artifacts`, until you open it there again. Loading or replaying a session opens nothing.
- An artifact you have open stays open when the agent makes another one.
- [Inline visuals](#inline-visuals) never open the panel. `Artifacts` lists them with every version.

## Theme and size messages

A render can follow the app theme by listening for this message from `parent` on frame load and theme changes:

```javascript
{
  type: "caudra:theme",
  version: 1,
  theme: "light", // or "dark"
  colors: {
    background: "…", foreground: "…", muted: "…", "muted-foreground": "…",
    primary: "…", "primary-foreground": "…", border: "…",
    accent: "…", "accent-foreground": "…"
  }
}
```

Check `event.source === parent`, `event.data.type === "caudra:theme"`, and `event.data.version === 1`. The message contains only theme data, and the color values are CSS colors. A render can set `--background`, `--foreground`, and the other named variables on its root element, then use them in its styles. The frame has an opaque origin, so the app posts the message with `"*"` as the target origin.

For automatic height, call `parent.postMessage({type: "caudra:height", version: 1, height: 420}, "*")` on load and after content changes, for example from a `ResizeObserver` on the content wrapper. Send the content height in CSS pixels, without a minimum height based on the viewport. The server injects no theme or resize script into a render.

| Height setting | Result |
| --- | --- |
| No message | The frame stays at 360 pixels. |
| A `caudra:height` message | The app accepts only this exact shape, and only from that frame's window and opaque origin. It clamps a finite positive height to between 200 and 1200 pixels, and limits the displayed frame to 80% of the viewport height. |
| Drag the resize handle | Overrides automatic sizing until the frame reloads. |

Charts and tables from `render.chart` and `render.table` handle these messages themselves. An SVG receives no messages and follows the theme through `prefers-color-scheme`, as [SVG document rules](#svg-document-rules) describes.

## The render module

The `code` tool's `render` module publishes SVG illustrations, charts, tables, and HTML pages to the web UI chat and the `Artifacts` panel. It requires a session open in the TUI or attached to an ACP client with `caudra/structuredOutput: 1`, and becomes unavailable when no such client remains.

| Call | Publishes | Default `display` |
| --- | --- | --- |
| `render.svg(svg, { title, display })` | A self-contained SVG document, kept as a standalone `.svg` file | `"inline"` |
| `render.chart({ title, type, rows, x, y, display })` | A line, bar, or scatter chart | `"inline"` |
| `render.table({ title, rows, columns, display })` | A table to sort and filter | `"inline"` |
| `render.html(html, { title, display })` | An HTML page | `"artifact"` |

- `display: "inline"` puts the visual in the reply, as [Inline visuals](#inline-visuals) describes. `display: "artifact"` shows it in its tool call card and [opens it beside the chat](#open-new-artifacts-automatically).
- `rows` is an array of objects, one per row, such as `[{ week: "W1", p95: 210 }]`. In a chart, `x` names the field for the horizontal axis, and `y` names one field or an array of fields, one series each. `help("render")` lists the other options.
- The published SVG or page can be up to 2 MiB. Caudra never drops rows to fit. A chart or table past its limits fails with a message that suggests aggregating the data or building a workbook with `sheet`.
- Keep secrets out of what you publish. The result contains `media`, `url`, and `title`. `media.sha256` identifies the stored file, and `url` is `/api/n/self/media/<sha256>`.
- Publishing again under the same `title` adds a version, which `Version` in [Artifacts](#artifacts) lists.
- In the TUI, the card shows the title, the byte count, and a link to a local sandboxed preview.

Pages from `render.html` run scripts in a sandbox without access to Caudra's origin or storage. HTTPS scripts, styles, and images can load from CDNs, except in a [space that limits websites](/docs/spaces/limits/#limit-websites). Fetch, WebSocket, and form submissions are blocked. Charts and tables load nothing from the network.

### Choose a visual

The agent offers a visual when it makes an answer clearer, even when you did not ask for one.

| The answer needs | Use |
| --- | --- |
| Shape, position, or layers, such as a struct's memory layout, the bits of a float, a cross-section, or a geometric proof | `render.svg` |
| Values over time, rankings, distributions, or correlations | `render.chart` |
| Rows to sort, filter, and compare | `render.table` |
| Controls, simulations, dashboards, reports, or prototypes | `render.html` |
| A standard flowchart or sequence | A Mermaid block in the reply |
| A diagram you will edit | The `drawing` module |
| A workbook you will edit | The `sheet` module |

### SVG document rules

`render.svg` takes one complete SVG document. It refuses a document that could crop or that reaches outside itself, with a message that says what to fix.

- The root is an `<svg>` element in the SVG namespace, with a `viewBox` whose width and height are positive numbers. The chat sizes the SVG from the `viewBox`, so fixed `width` and `height` attributes that would crop the drawing fail.
- The document holds no scripts, event handlers, foreign content such as `<foreignObject>`, DTD, or reference to a remote file. Local definitions, gradients, markers, masks, paths, and text work.
- A downloaded `.svg` file opens without the chat's sandbox, so these rules keep the file itself safe to open.

The chat sets the SVG's color scheme from the app theme. To follow it, set colors in a `<style>` element with a `prefers-color-scheme: dark` media query, and choose default colors that stay readable when the file opens on its own. `help("render")` has a starter `<style>`.

### Screenshots of a visual

`render.screenshot` draws a visual to a PNG, so the agent can check it with `view_image` before replying. Pass exactly one of these:

| Argument | Draws |
| --- | --- |
| `media` | The `media.sha256` from an earlier render call |
| `svg` | A draft SVG document |
| `html` | A draft HTML page |

A screenshot needs a running `caudra serve` and an installed browser for the [built-in browser](/docs/serve/browser/).

The server draws a screenshot in a hidden tab of the project's built-in browser, with the same sandbox, content policy, and theme as the web UI frame. An SVG draws as an SVG, without an HTML page around it. The tab refuses any other navigation and never appears in the web UI. The result gives `path`, `width`, and `height` for a PNG in the scratch directory.

| Option | Value |
| --- | --- |
| `width`, `height` | Viewport defaults to 800 by 600 pixels, maximum 2048 each |
| `full_page: true` | Capture up to 4096 pixels of page height |
| `theme` | `light` or `dark`. An SVG sees it through `prefers-color-scheme`. |
