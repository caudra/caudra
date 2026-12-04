---
name: slide-decks
description: Make slides, a slide deck or decks, a presentation or presentations, a pitch deck, a talk, a keynote, a slideshow, lecture or workshop slides, as Excalidraw drawings with the drawing module. Covers layouts, speaker notes, step-by-step reveals, presenting, and exporting slides to PDF or PNG. Load before creating a deck.
---

# Slides

A deck is an `.excalidraw` drawing whose frames are the slides. Each frame is 1920 by 1080 and named `N Title`, such as `3 Peak page load is 1.8 s`. Build decks with the `drawing` module of the `code` tool. `help("drawing")` lists every option.

One slide holds one idea. Its title states the takeaway, and the speaker notes hold what the speaker says.

## Workflow

1. Outline the talk as slide titles, each a short sentence. Plan about one slide per minute of talk.
2. Create the whole deck in one `drawing.create` call, with a `{ type: "slide", name, notes, elements }` entry per slide. Positions in `elements` count from the slide's top left.
3. Call `drawing.slides` and fix every issue it reports.
4. When `caudra serve` runs, call `drawing.render`, then `view_image` on each PNG it saves. Fix what looks wrong: overlaps, crowding, text crossing a shape.
5. Tell the user where the deck is. They open it in the web UI and press **Present**, or you write a PDF with `drawing.export`.

```js
await drawing.create("talks/kickoff.excalidraw", { elements: [
  { type: "slide", name: "1 Project kickoff", notes: "Welcome everyone. This takes ten minutes.", elements: [
    { type: "text", x: 960, y: 480, text: "Project kickoff", fontSize: 96, textAlign: "center", verticalAlign: "middle" },
  ] },
  { type: "slide", name: "2 We ship in three phases", notes: "Three phases. [step] Each one ends with a demo.", elements: [
    { type: "text", x: 120, y: 100, text: "We ship in three phases", fontSize: 72 },
    { type: "text", x: 160, y: 320, text: "• Design, build, launch", fontSize: 48 },
    { type: "text", x: 160, y: 440, text: "• A demo at the end of each", fontSize: 48, step: 1 },
  ] },
] });
return await drawing.slides("talks/kickoff.excalidraw");
```

## Features

| Feature | How | Page |
|---|---|---|
| Slide | `{ type: "slide", name: "N Title", elements: [...] }` | `slide-decks/layouts` |
| Speaker notes | `notes: "..."` on the slide, `[step]` before each step's part | `slide-decks/notes-and-steps` |
| Step-by-step reveal | `step: 1` to `99` on an element. A label follows its shape | `slide-decks/notes-and-steps` |
| Backup slide | `hidden: true` on the slide | `slide-decks/notes-and-steps` |
| Transition | `transition: "fade"`, `"slide"`, `"zoom"` or `"none"` on the slide. Present ignores it for now | `slide-decks/notes-and-steps` |
| Change a setting | `drawing.update(path, id, { notes })`, `null` removes one | `slide-decks/notes-and-steps` |
| Check the deck | `drawing.slides(path)` | `slide-decks/notes-and-steps` |
| Look at slides | `drawing.render(path, { slides, step, theme })`, then `view_image` | `slide-decks/export` |
| PDF or PNG files | `drawing.export(path, { to, slides, steps, notes, theme })` | `slide-decks/export` |
| Type, color, fonts | `fontSize`, `strokeColor`, `fontFamily`, `roughness` | `slide-decks/style` |
| Deck from a document | the argument on the slides, the detail in the notes | `slide-decks/from-doc` |
| A whole deck | six slides with notes, steps and checks | `slide-decks/example` |

## Presenting

**Present** in the web UI shows the slides full screen in number order and skips hidden ones. Arrow keys, Space and swipes move between slides. Its **Export** menu downloads a PDF, a PDF with steps, a handout with notes, every slide as a PNG, or the slide on screen. Present shows each slide whole and without a transition. Steps appear one per page in **PDF with steps** and in `drawing.export` with `steps: true`.

## Rules of thumb

- At most six lines and about 40 words a slide. `drawing.slides` reports more than 80 words.
- Titles 72 px at x 120, y 100. Bullets 48 px, 120 px apart. Other body text 32 to 40 px. Nothing under 24 px.
- Keep text 80 px from every edge, and content between y 260 and 900.
- A `text` never wraps. Break lines with `\n`, or use a shape's `label`, which wraps.
- Keep each arrow within one slide. Present cuts off what crosses the slide's edge.
- Number slides from 1 without gaps, and give each slide an `id` to update it later.
