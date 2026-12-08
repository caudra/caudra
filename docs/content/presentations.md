---
title: "Presentations"
description: "Build slide decks as Excalidraw drawings with the agent, present them with steps, speaker notes, a presenter view and ink, and export them to PDF or PNG (experimental)."
---

A Caudra slide deck is an Excalidraw `.excalidraw` drawing, and each frame in it is a slide. The agent builds and checks decks with the `drawing` calls of the [`code` tool](/docs/code/#tools-reached-from-code). You present and export them in the web UI of [`caudra serve`](/docs/serve/), which is experimental and needs `serve = true` under [`[experimental]`](/docs/serve/#turn-it-on).

The deck stays an ordinary drawing, which excalidraw.com and Obsidian open.

## Coming from Slidev

| Slidev | Caudra |
|---|---|
| A `slides.md` file | An `.excalidraw` drawing |
| A slide between `---` separators | A frame named `<n> <title>`, such as `3 Results` |
| Speaker notes in an HTML comment | `notes` on the frame |
| `v-click` | `step` on an element |
| `[click]` in the notes | `[step]` in the notes |
| `hide: true` | `hidden: true` on the frame |
| `transition:` | `transition` on the frame: `fade`, `slide`, `zoom` or `none` |
| Presenter mode | **Presenter** in Present, with an audience window |
| Drawing mode | Ink, with **Keep on slide** to save it |
| `slidev export` | The **Export** menu, or `drawing.export` |

## Decks

Each frame is a slide, 1920 by 1080 pixels unless the agent gives it another size. Present letterboxes a slide that is not 16:9.

A frame's name sets its place in the deck. Frames whose names start with a number, such as `1 Intro` or `2. Goals`, come first, in that number's order. The other frames follow from top to bottom, then left to right. A slide shows only its frame, cut at the frame's edge.

## Ask the agent for a deck

Ask for slides, a deck, a presentation, a pitch deck or a keynote, such as "make a ten minute talk about our caching work from docs/caching.md". The agent then loads the builtin [`slide-decks` skill](/docs/skills/#slide-decks), which holds the layouts, the type sizes and the workflow. It outlines the talk, creates every slide in one call, runs `drawing.slides` and fixes what it reports. With `caudra serve` running, it also renders each slide with `drawing.render` and looks at the pictures before it answers.

The agent builds Typst slides only when you ask for Typst. To bring in an existing PowerPoint deck, ask the agent to read it. The `docs` calls [read `.pptx` files](/docs/documents/) with their speaker notes.

The skill is on by default. To turn it off, set `slide_decks = false` under `[plugins.skill]` in `caudra.toml`. The `drawing` calls keep working without it.

## Slide settings

Caudra keeps a deck's settings in `customData.slide` on each frame or element. Excalidraw keeps that field when it saves, but shows no control for it. Ask the agent to change them, or edit the notes in the [presenter view](#presenter-view).

| Setting | On | Value |
|---|---|---|
| `notes` | a frame | The speaker notes, in Markdown |
| `hidden` | a frame | `true` keeps the slide out of Present and exports |
| `transition` | a frame | `fade`, `slide`, `zoom` or `none`. A slide without one fades |
| `step` | any element on a slide | A whole number from 1 to 99, the step on which the element first shows |

Elements without a step show with the slide. A label shows with its shape, and an arrow without a step shows with the latest of the elements it connects.

Put `[step]` in the notes where each step starts. The text before the first marker goes with the slide as it first shows, and the text after the second marker goes with step 2:

```text
A page load has two parts. [step] The app itself takes 120 ms. [step] The database takes the rest.
```

## Check a deck

`drawing.slides` lists the slides in Present's order with their titles, steps and notes, and names what makes each one hard to present:

- Elements past the frame's edge, or elements in no frame that show on two slides.
- Text under 24 pixels on a 1920-wide slide, and labels that overflow their shapes.
- Empty slides, and slides with more than 80 words.
- Skipped step numbers, and more `[step]` markers than the slide has steps.
- Shared or skipped slide numbers, frames without a number, and sizes that are not 16:9 or differ from the first slide.

Ask the agent to check a deck you edited by hand, such as "check talks/kickoff.excalidraw with drawing.slides and fix what it finds".

## Present

**Present** in the toolbar of a drawing with at least one frame shows the deck over the whole page. It works in the editor, in a picture of a drawing, in a stored version in **Artifacts**, and on a phone. It skips hidden slides. When the file changes during the talk, Present stays on the slide you were on.

The address of a deck opened from **Files** names the slide and the step, such as `?panel=files&file=talks/kickoff.excalidraw&present=1&slide=3&step=1`. `slide` counts from 1 and `step` from 0. Reload or share the address to open Present at the same place. Opening Present again in the same browser resumes where you left the deck. A deck opened from another worktree than the session's leaves the address as it is.

| Keys | Action |
|---|---|
| `→`, Space, Page Down | Next step |
| `←`, Shift+Space, Page Up | Previous step |
| `↓`, Shift+`→` | Next slide, skipping its steps |
| `↑`, Shift+`←` | Previous slide |
| Home, End | First or last slide |
| A number, then Enter | Go to that slide |
| `g` | Find a slide by number or title |
| `o` | Overview of every slide. Move with the arrows, and Enter opens the selected one |
| `f` | Full screen |
| `b` or `.` | Black screen |
| `w` | White screen |
| `p` | [Presenter view](#presenter-view) and an audience window |
| `d`, `e`, `z`, Shift+`z`, `c` | [Ink](#ink) |
| `?` | Key help |
| Esc | Close what is open, stop drawing, then leave Present |

On a black or white screen, any key shows the slide again. On a touch screen, swipe sideways to step and up or down to change slides, or tap near the left or right edge to step. Hold the mouse button or a finger on the slide to point with a laser, whose trail fades and never reaches the file.

The slide's number and title show for a moment after each change, and **Slides** shows every slide in a strip. **Add slide** adds a picture of the slide and a note that names the frame and its shapes by id to a [session](/docs/serve/#add-to-a-session). While Present runs, the screen stays on where the browser allows it, and the mouse pointer hides after 2 seconds without moving.

Transitions run when a slide comes in, and steps crossfade. With [**Effects**](/docs/serve/#web-ui) set to **Reduced** under **Appearance**, or with the system asking for reduced motion, every change is instant.

## Presenter view

**Presenter** in Present's top bar, or `p`, turns the page into the presenter view and opens a window for the audience. It works for a drawing opened from **Files** in the session's worktree. When the browser lets the page see your screens, the audience window opens on the other screen. Press `f` in that window to fill the screen. When the browser blocks the window, Present says so, and **Open audience window** tries again. When the audience window is already open, **Open audience window** and `p` bring it to the front.

The presenter view shows:

- The current slide at its step, and **Up next**, the next step or the next slide.
- The notes, with the part for the current step highlighted, past parts dimmed, and the current part scrolled into view. Double-click a part or select its **Step** chip to go to that step. The font buttons change the notes' size, and the browser remembers it.
- The timer, which counts up. Set **Minutes** to count down instead, and a bar shows whether you are **On pace**, **Behind pace** or **Over time** for the slides reached.
- The time of day, the slide's place such as `3 / 12`, and a slider over the slide's steps.

**Edit** above the notes turns them into text. **Save** writes them into the frame's `customData.slide.notes`, and **Cancel** or Esc leaves them as they were. Notes hold at most 64 KiB. When the notes changed in the file while you edited them, Present asks before saving: **Use theirs** drops your draft, and **Save mine** overwrites them. Editing is offered only when the drawing can be edited. Leaving Present while a draft is not saved asks first, since leaving drops it.

The audience window follows the presenter's slide, step, blank screen, laser and ink. Keys that move the talk in the audience window move it in the presenter view too. Esc in the audience window only leaves full screen. When you leave Present in the presenter view, the audience window shows that the talk ended, or closes.

The two windows talk through the browser's `BroadcastChannel`, so both must run in the same browser on the same machine.

## Ink

`d` or **Draw** turns on ink mode, in which a drag draws over the slide. The ink bar holds:

- **Pen**, **Highlighter** and **Eraser**, which erases whole strokes.
- Five colours: black on light slides or white on dark ones, red, blue, green and yellow.
- **Undo**, **Redo** and **Clear slide**.
- **Stylus draws**, on by default, which lets a stylus draw while ink mode is off. Fingers and the mouse still move the talk.
- **Keep on slide**.

`e` switches to the eraser, `z` undoes, Shift+`z` redoes, and `c` clears the slide. In ink mode, Ctrl+`z` and Ctrl+`y` also undo and redo, and Esc stops drawing. A slide holds up to 300 strokes, and a talk up to 500,000 ink points. Undo and redo stop at the talk's limit too.

Ink stays on its slide until you leave Present, and the audience window shows it too. A stroke shows from the step it was drawn at, so stepping back hides it. Ink never touches the file unless you select **Keep on slide**, which saves the slide's ink into its frame as freehand strokes. Keeping refuses, and says why, when the drawing is read-only or when the strokes would take it past the limits on a drawing's size.

## Export

**Export** beside **Present**, and in Present's top bar, downloads the deck:

| Item | Result |
|---|---|
| **PDF** | One page per slide at its last step, each page the size of its frame |
| **PDF with steps** | One page per step |
| **Handout with notes** | Each slide on a page with its notes below it, without the `[step]` markers. Notes too long for the page are cut short |
| **Slides as PNG (zip)** | One PNG per slide, named by number and title, such as `02-goals.png` |
| **This slide as PNG** | The slide on screen at the step shown, in Present only. A slide with steps adds the step to the name, such as `02-goals-1.png` |

The server prints the deck in a hidden tab of the project's [built-in browser](/docs/serve/#built-in-browser-experimental). The PDF's outline names each slide where that Chromium supports outlines. When the server has no browser to print in, the PDF items open your browser's print dialog instead, where **Save as PDF** saves the deck. A project exports one deck at a time and the server two, and an export started while those run fails at once.

The agent has two calls of its own:

- `drawing.render(path, { slides, step, theme })` saves PNGs of up to 20 slides in the scratch directory, and the agent looks at them with `view_image`.
- `drawing.export(path, { to, slides, steps, notes, theme })` writes a PDF, one PNG, or a folder of PNGs into the project. It asks to write `to` as the file tools do, and holds at most 200 pages.

`slides` names slides by their place in Present, counting from 1 and skipping hidden slides, which `drawing.slides` gives as each slide's `position`. Both calls draw in the built-in browser of a running `caudra serve` built with the web UI. Without one, the agent says so and still checks the deck with `drawing.slides`. Exports skip hidden slides.

## Not supported yet

- A phone as a remote for a talk on another device.
- Presenter and audience windows on different machines or browsers.
- PPTX export.
- Recording a talk.
- Morph transitions that move shared elements from one slide to the next.
