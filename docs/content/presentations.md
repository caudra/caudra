---
title: "Presentations"
description: "Build slide decks as Excalidraw drawings with the agent, present them with steps, speaker notes, a presenter view and ink, and export them to PDF or PNG."
---

A Caudra deck is an Excalidraw `.excalidraw` drawing. Each frame is a slide. The agent builds and checks decks through `drawing` in the [`code` tool](/docs/code/#tools-reached-from-code). Present and export them in the [`caudra serve` web UI](/docs/serve/), or open the drawing in excalidraw.com or Obsidian.

## Coming from Slidev

Caudra uses frames and elements for the slide settings you write in Slidev Markdown.

| Slidev | Caudra |
|---|---|
| A `slides.md` file | An `.excalidraw` drawing |
| A slide between `---` separators | A frame named `<n> <title>`, such as `3 Results` |
| Speaker notes in an HTML comment | `notes` on the frame |
| `v-click` | `step` on an element |
| `[click]` in the notes | `[step]` in the notes |
| `hide: true` | `hidden: true` on the frame |
| `transition:` | `transition` on the frame: `fade`, `slide`, `zoom` or `none` |
| Presenter mode | `Presenter` in Present, with an audience window |
| Drawing mode | Ink, with `Keep on slide` to save it |
| `slidev export` | The `Export` menu, or `drawing.export` |

## Decks

Frames default to 1920 by 1080 pixels unless the agent sets another size. `Present` clips content at the frame edge and letterboxes slides outside 16:9.

| Frame name | Order |
| --- | --- |
| Starts with a number, such as `1 Intro` or `2. Goals` | First, by number |
| Other names | Next, top to bottom then left to right |

## Ask the agent for a deck

Ask for slides, a deck, a presentation, a pitch deck, or a keynote. For example:

```text
Make a ten-minute talk about our caching work from docs/caching.md.
```

The built-in [`slide-decks` skill](/docs/skills/#slide-decks) supplies layouts, type sizes, and the workflow. The agent outlines the talk, creates the slides, and fixes issues from `drawing.slides`. With `caudra serve` running, it also reviews images of each slide from `drawing.render` before answering.

- For Typst slides, ask for Typst explicitly.
- To reuse a PowerPoint deck, ask the agent to [read the `.pptx`](/docs/documents/#read-word-powerpoint-and-excel-files) with `docs`, including speaker notes.
- The skill defaults to on. Set `slide_decks = false` under `[plugins.skill]` in `caudra.toml` to disable it. `drawing` calls remain available.

## Slide settings

Caudra keeps a deck's settings in `customData.slide` on each frame or element. Excalidraw keeps that field when it saves but has no controls for it, so ask the agent to change the settings or edit the notes in [presenter view](#presenter-view).

| Setting | On | Value |
|---|---|---|
| `notes` | a frame | The speaker notes, in Markdown |
| `hidden` | a frame | `true` keeps the slide out of Present and exports |
| `transition` | a frame | `fade`, `slide`, `zoom` or `none`. A slide without one fades |
| `step` | any element on a slide | A whole number from 1 to 99, the step on which the element first shows |

- Elements without `step` appear with the slide. Labels appear with their shapes. An arrow without `step` appears with the last element it connects.
- Put `[step]` where each step starts in the notes. Text before the first marker accompanies the initial slide. The second marker starts step 2.

```text
A page load has two parts. [step] The app itself takes 120 ms. [step] The database takes the rest.
```

## Check a deck

`drawing.slides` lists titles, steps, and notes in presentation order. Ask the agent to check manual edits, for example:

```text
Check talks/kickoff.excalidraw with drawing.slides and fix what it finds.
```

| Check | Problems reported |
| --- | --- |
| Placement | Elements outside frame edges or unframed elements visible on two slides |
| Text | Below 24 pixels on a 1920-pixel-wide slide, or labels overflowing shapes |
| Content | Empty slides or more than 80 words |
| Steps | Missing step numbers or more `[step]` markers than steps |
| Frames | Duplicate, skipped, or absent numbers. Sizes outside 16:9 or different from the first slide |

## Present

Choose `Present` in the toolbar of a drawing with at least one frame to fill the page. You can present from the editor, a drawing image, or a saved version in `Artifacts`, including on a phone.

- `Present` skips hidden slides, stays on the current slide when the file changes, and resumes in the same browser where you left off.
- From `Files` in the session's worktree, reload or share the address to return to a slide and step. For example, `?panel=files&file=talks/kickoff.excalidraw&present=1&slide=3&step=1` counts slides from 1 and steps from 0. Another worktree leaves the address unchanged.

| Keys | Action |
| --- | --- |
| `→`, `Space`, `Page Down` | Next step |
| `←`, `Shift+Space`, `Page Up` | Previous step |
| `↓`, `Shift+→` | Next slide without stepping |
| `↑`, `Shift+←` | Previous slide |
| `Home`, `End` | First or last slide |
| Number, then `Enter` | Go to that slide |
| `g` | Find a slide by number or title |
| `o` | Open the overview. Move with arrows and press `Enter` to open a slide |
| `f` | Full screen |
| `b` or `.`, `w` | Black or white screen. Any key restores the slide |
| `p` | [Presenter view](#presenter-view) and audience window |
| `d` | [Ink](#ink) |
| `?` | Key help |
| `Esc` | Close open controls, stop drawing, then leave `Present` |

| Gesture or control | Action |
| --- | --- |
| Swipe sideways or tap near the left or right edge | Change steps |
| Swipe up or down | Change slides |
| Hold the mouse button or a finger on the slide | Point with a laser. The trail fades without changing the file |
| `Slides` | Show all slides in a strip |
| `Add slide` | Add a picture and a note identifying the frame and shapes by ID to a [session](/docs/serve/composer/#add-to-a-session) |

After each slide change, the slide's number and title show for a moment. The screen stays on where the browser allows it. The pointer hides after 2 seconds of inactivity.

Slides transition on entry and steps crossfade. For instant changes, choose `Reduced` for [Effects](/docs/serve/web-ui/) under `Appearance` or enable reduced motion on your system.

## Presenter view

`Presenter` gives you notes and timing controls while the audience follows the talk in another window of the same browser on the same machine.

1. Open a drawing from `Files` in the session's worktree and start [Present](#present).
2. Choose `Presenter` in the top bar or press `p`. The audience window opens on the other screen if the browser can see your screens.
3. If the browser blocks the window, `Present` reports it. Choose `Open audience window` to retry. That button or `p` brings an open window forward.
4. Press `f` in the audience window for full screen.

| Presenter control | What you see or change |
| --- | --- |
| `Up next` | Next step or slide beside the current step |
| Notes | The current part scrolls into view and highlights. Past parts dim. Double-click a part or choose its `Step` chip to jump |
| Font buttons | Change note size for this browser |
| Timer | Counts up by default. Set `Minutes` for a countdown and a progress bar showing `On pace`, `Behind pace`, or `Over time` for the slides reached |
| Position | Time of day, slide count such as `3 / 12`, and a step slider |

The audience follows your slide, step, blank screen, laser, and ink. Navigation keys in either window move both. `Esc` in the audience window only exits full screen. Leaving `Present` in presenter view closes the audience window or shows an end notice.

### Edit speaker notes

For editable drawings, `Edit` above the notes opens a text draft of up to 64 KiB.

- `Save` writes the notes to the frame. `Cancel` or `Esc` leaves them unchanged.
- If the file's notes changed during editing, `Use theirs` discards your draft and `Save mine` overwrites the file's notes.
- Leaving `Present` asks first because unsaved drafts disappear.

## Ink

Press `d` or choose `Draw` to draw over a slide by dragging. The audience sees each stroke from the step where you drew it. Stepping back hides it.

| Ink bar | Keys and behaviour |
| --- | --- |
| `Pen`, `Highlighter` | Draw or highlight in black on light slides or white on dark ones, red, blue, green, or yellow |
| `Eraser` | `e` selects the eraser for whole strokes |
| `Undo`, `Redo` | `z`, `Shift+z`. In ink mode, `Ctrl+z` and `Ctrl+y` also work |
| `Clear slide` | `c` |
| `Stylus draws` | On by default. A stylus draws outside ink mode while fingers and mouse navigate |
| `Keep on slide` | Save this slide's ink as freehand strokes in the frame |

- `Esc` stops drawing. Ink stays on its slide until you leave `Present`, and never changes the file unless you choose `Keep on slide`.
- Each slide holds up to 300 strokes. A talk holds up to 500,000 ink points, and undo and redo stop at that limit too.
- `Keep on slide` refuses and says why when the drawing is read-only or the strokes would take it past the limits on a drawing's size.

## Export

Choose `Export` beside `Present` or in its top bar to download the deck without hidden slides.

| Item | Result |
|---|---|
| `PDF` | One page per slide at its last step, each page the size of its frame |
| `PDF with steps` | One page per step |
| `Handout with notes` | Each slide on a page with its notes below it, without the `[step]` markers. Notes too long for the page are cut short |
| `Slides as PNG (zip)` | One PNG per slide, named by number and title, such as `02-goals.png` |
| `This slide as PNG` | The slide on screen at the step shown, in `Present` only. A slide with steps adds the step to the name, such as `02-goals-1.png` |

- The server prints the deck in the project's [built-in browser](/docs/serve/browser/). The PDF outline names each slide where that Chromium supports outlines. Without a server browser, PDF options open your browser's print dialog. Choose `Save as PDF`.
- One project can export one deck at a time and the server can export two. Extra requests fail immediately.

The agent renders and exports decks with two calls. Both draw in the built-in browser of a running `caudra serve` built with the web UI. Without one, the agent says so and still checks the deck with `drawing.slides`.

| Call | Output |
| --- | --- |
| `drawing.render(path, { slides, step, theme })` | PNGs of up to 20 slides in the scratch directory for review with `view_image` |
| `drawing.export(path, { to, slides, steps, notes, theme })` | A PDF, PNG, or folder of PNGs in the project, up to 200 pages. Writes to `to` need the same permission as file tools |

Both calls take `slides` by `position` from `drawing.slides`, counting visible slides from 1 in presentation order.

## Not supported yet

These presentation features are not available yet:

- A phone as a remote for a talk on another device.
- Presenter and audience windows on different machines or browsers.
- PPTX export.
- Recording a talk.
- Morph transitions that move shared elements from one slide to the next.
