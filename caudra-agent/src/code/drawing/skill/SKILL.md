---
name: slide-decks
description: Make slides, a slide deck or decks, a presentation or presentations, a pitch deck, a keynote, a slideshow, or lecture slides as Excalidraw drawings. Covers layouts, speaker notes, reveals, presenting, and exporting decks. Load before creating a deck.
---

# Slides

A deck is an `.excalidraw` drawing whose frames are the slides. Each frame is 1920 by 1080 and named `N Title`, such as `3 Peak page load is 1.8 s`. Build decks with the `drawing` module of the `code` tool. `help("drawing")` lists every option.

One slide holds one idea. Its title states the takeaway, and the speaker notes hold what the speaker says.

## Workflow

1. Outline the talk as slide titles, each a short sentence. Plan about one slide per minute of talk.
2. Create the whole deck in one `drawing.create` call, with a `{ type: "slide", name, notes, elements }` entry per slide. Positions in `elements` count from the slide's top left.
3. Call `drawing.slides` and fix every issue it reports.
4. Call `drawing.render`, then `view_image` on each PNG it saves, and fix what looks wrong: overlaps, crowding, text crossing a shape. It draws at most 20 slides a call, so render a longer deck in batches with `slides`, such as `{ slides: [21, 22, 23] }`.
5. Tell the user where the deck is, and write files with `drawing.export` when they ask for them.

`drawing.render` and `drawing.export` draw in the browser of a running `caudra serve`, which needs `[experimental] serve`. When a call fails because no `caudra serve` runs, tell the user to start it, and rely on `drawing.slides` until then. When the error says the browser is missing, pass that on to the user too.

```js
await drawing.create("talks/kickoff.excalidraw", { elements: [
  { type: "slide", name: "1 Project kickoff", notes: "Welcome everyone. This takes ten minutes.", elements: [
    { type: "text", x: 960, y: 480, text: "Project kickoff", fontSize: 96, textAlign: "center", verticalAlign: "middle" },
  ] },
  { type: "slide", name: "2 We ship in three phases", notes: "Three phases. [step] Each one ends with a demo.", elements: [
    { type: "text", x: 120, y: 100, text: "We ship in three phases", fontSize: 72 },
    { type: "text", x: 160, y: 300, text: "• Design, build, launch", fontSize: 48 },
    { type: "text", x: 160, y: 420, text: "• A demo at the end of each", fontSize: 48, step: 1 },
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
| Transition | `transition: "fade"`, `"slide"`, `"zoom"` or `"none"` on the slide | `slide-decks/notes-and-steps` |
| Change a setting | `drawing.update(path, id, { notes })`, `null` removes one | `slide-decks/notes-and-steps` |
| Look at slides | `drawing.render(path, { slides, step, theme })`, then `view_image` | `slide-decks/export` |
| PDF or PNG files | `drawing.export(path, { to, slides, steps, notes, theme })` | `slide-decks/export` |
| Type, color, fonts | `fontSize`, `strokeColor`, `fontFamily`, `roughness` | `slide-decks/style` |
| Deck from a document | the argument on the slides, the detail in the notes | `slide-decks/from-doc` |
| A whole deck | six slides with notes, steps and checks | `slide-decks/example` |

## Presenting and files

The user shows a deck with **Present** and the **Export** menu in the web UI of `caudra serve`, which needs `[experimental] serve`. Present reveals one step per key press and skips hidden slides. Its presenter view shows the next slide, a timer and the notes, with the part for the current step highlighted. The speaker can draw over a slide, and **Keep on slide** saves that ink in the frame as `freedraw` elements.

`drawing.export` writes into the project. A `to` ending in `.pdf` gets a PDF, and one ending in `.png` gets one page. A folder gets a PNG per slide named `<nn>-<title>.png`, or per step named `<nn>-<title>-<step>.png` with `steps: true`. A folder is a path that exists as one, ends in `/`, or has no extension. `notes: true` makes a PDF handout with the notes under each slide.

## Rules of thumb

- At most six lines and about 40 words a slide. `drawing.slides` reports more than 80 words.
- Titles are 72 px at x 120, y 100, and under about 40 characters, so they fit on one line.
- Bullets are 48 px at x 160, the first at y 300 and each next one 120 px lower. Other body text is 32 to 40 px. Nothing is under 24 px.
- Text keeps 120 px from the left and right edges and 80 px from the top and bottom. Content sits between y 260 and 900, and a 24 px source line at y 950. Background shapes may run to the edge.
- A `text` never wraps. Break lines with `\n`, or use a shape's `label`, which wraps.
- Letters, digits, `•`, `–`, `×`, `€` and `%` show in every font. `→`, `✓`, `≤` and most other symbols come from a fallback font and look out of place, so write words or draw an `arrow`.
- Keep each arrow within one slide. Present cuts off what crosses the slide's edge.
- Number slides from 1 without gaps. Give a slide an `id` when a later call will change it, or read its id from `drawing.slides`.
