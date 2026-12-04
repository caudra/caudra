# Slide layouts

Nine layouts cover most talks. Each one below is a complete call that runs as written. Each makes a deck of one slide, so its name starts with 1. Copy its `{ type: "slide", ... }` object into your own `drawing.create` call, then change the number and the words.

All coordinates count from the slide's top left on a 1920 by 1080 canvas:

| Area | Box |
|---|---|
| Title | text at x 120, y 100, 72 px |
| Content | x 120 to 1800, y 260 to 900 |
| Footer (source, page note) | y 940 to 990, 24 px |
| Margin kept clear | 80 px on every side, 120 px left and right for text |

Things that hold for every layout:

- A `text` element never wraps. Break long lines yourself with `\n`, or put the text in a shape's `label`, which wraps to the shape's width.
- `x` and `y` of a text are where its alignment point goes. With `textAlign: "center"`, `x` is the middle of the line, and with `verticalAlign: "middle"`, `y` is the middle of the block. Centering a text on the slide is `x: 960` with `textAlign: "center"`.
- Text takes its color from `strokeColor`.
- Text and labels on a slide default to 32 px. Give `fontSize` for anything else.
- `step` on an element makes it show from that step. A label shows with its shape. See `slide-decks/notes-and-steps`.

## Title

The first slide: the talk's title, one line on why it matters, and who is speaking.

```js
await drawing.create("talks/layout-title.excalidraw", { elements: [
  { type: "slide", name: "1 Why we cache", notes: "Introduce yourself. Say the talk takes six minutes and ends with one decision.", elements: [
    { type: "text", x: 960, y: 420, text: "Why we cache", fontSize: 96, textAlign: "center", verticalAlign: "middle" },
    { type: "line", x: 760, y: 510, points: [[0, 0], [400, 0]], strokeColor: "#1971c2", strokeWidth: 4 },
    { type: "text", x: 960, y: 590, text: "Faster pages without new servers", fontSize: 40, textAlign: "center", verticalAlign: "middle", strokeColor: "#343a40" },
    { type: "text", x: 960, y: 900, text: "Ada Lovelace · Platform team · March 2026", fontSize: 28, textAlign: "center", verticalAlign: "middle", strokeColor: "#343a40" },
  ] },
] });
```

## Section divider

Marks the start of a part in a talk of more than about ten slides. A band of color on the left, the part number, and the part's title.

```js
await drawing.create("talks/layout-section.excalidraw", { elements: [
  { type: "slide", name: "1 How the cache works", transition: "slide", elements: [
    { type: "rectangle", x: 0, y: 0, width: 640, height: 1080, strokeColor: "#a5d8ff", backgroundColor: "#a5d8ff", roughness: 0 },
    { type: "text", x: 320, y: 540, text: "02", fontSize: 200, textAlign: "center", verticalAlign: "middle", strokeColor: "#1971c2" },
    { type: "text", x: 760, y: 490, text: "How the cache works", fontSize: 80, verticalAlign: "middle" },
    { type: "text", x: 760, y: 600, text: "Keys, expiry and invalidation", fontSize: 40, verticalAlign: "middle", strokeColor: "#343a40" },
  ] },
] });
```

The band touches the slide's edges on purpose. Only text needs the margin.

## Bullets

Up to five short points under a title that states the takeaway. Use one `text` element per bullet, 48 px and 120 px apart, for two reasons: each bullet can take its own `step`, and a bullet that runs too long shows up alone in `drawing.slides`. Keep each bullet under about 60 characters, so it fits the 1680 px content width.

```js
await drawing.create("talks/layout-bullets.excalidraw", { elements: [
  { type: "slide", name: "1 Every page waits on the same query", notes: "Start with the symptom. [step] Fourteen queries per page. [step] Most of them return the same rows. [step] That shows up as 1.8 seconds at peak. [step] And the database has little room left.", elements: [
    { type: "text", x: 120, y: 100, text: "Every page waits on the same query", fontSize: 72 },
    { type: "text", x: 160, y: 300, text: "• The product page runs 14 queries", fontSize: 48, step: 1 },
    { type: "text", x: 160, y: 420, text: "• 11 of them return the same rows", fontSize: 48, step: 2 },
    { type: "text", x: 160, y: 540, text: "• p95 page load is 1.8 s at peak", fontSize: 48, step: 3 },
    { type: "text", x: 160, y: 660, text: "• The database runs at 85% CPU", fontSize: 48, step: 4 },
  ] },
] });
```

One multi-line text (`"• a\n• b\n• c"`) also passes the checks, but its bullets reveal together and sit only 60 px apart at 48 px. Use it for a list that shows at once and is no more than four lines.

## Two columns

Two sides of one question: before and after, option A and option B, problem and fix. A card behind each column groups it. The right column shows on step 1.

```js
await drawing.create("talks/layout-columns.excalidraw", { elements: [
  { type: "slide", name: "1 Two ways to make reads fast", notes: "Both options make reads faster. [step] The cache costs far less and ships this sprint.", elements: [
    { type: "text", x: 120, y: 100, text: "Two ways to make reads fast", fontSize: 72 },
    { type: "rectangle", x: 120, y: 260, width: 800, height: 480, strokeColor: "#e03131", backgroundColor: "#ffc9c9" },
    { type: "text", x: 180, y: 300, text: "Bigger database", fontSize: 48, strokeColor: "#e03131" },
    { type: "text", x: 180, y: 410, text: "• $4,000 more each month", fontSize: 40 },
    { type: "text", x: 180, y: 510, text: "• Two weeks to migrate", fontSize: 40 },
    { type: "text", x: 180, y: 610, text: "• Every query a bit faster", fontSize: 40 },
    { type: "rectangle", x: 1000, y: 260, width: 800, height: 480, strokeColor: "#2f9e44", backgroundColor: "#b2f2bb", step: 1 },
    { type: "text", x: 1060, y: 300, text: "Read cache", fontSize: 48, strokeColor: "#2f9e44", step: 1 },
    { type: "text", x: 1060, y: 410, text: "• $300 more each month", fontSize: 40, step: 1 },
    { type: "text", x: 1060, y: 510, text: "• Ships this sprint", fontSize: 40, step: 1 },
    { type: "text", x: 1060, y: 610, text: "• Hot pages 10x faster", fontSize: 40, step: 1 },
  ] },
] });
```

Each element that should wait needs its own `step`. Text placed over a card does not follow the card's step.

## Diagram

Boxes and arrows for a flow, an architecture or a process. Give each box an `id`, a `label`, and room: about 360 by 180 px for a one or two word label at 40 px. Draw each arrow from one box's edge to the next box's edge. Caudra binds the ends, and an arrow without a `step` shows once both of its boxes do.

```js
await drawing.create("talks/layout-diagram.excalidraw", { elements: [
  { type: "slide", name: "1 The cache sits in front of the database", notes: "Today the app asks the database every time. [step] The cache answers repeated reads. [step] A hit takes 2 ms, a miss still costs 180 ms.", elements: [
    { type: "text", x: 120, y: 100, text: "The cache sits in front of the database", fontSize: 72 },
    { type: "rectangle", id: "app", x: 160, y: 460, width: 360, height: 180, strokeColor: "#1971c2", backgroundColor: "#a5d8ff", label: { text: "App", fontSize: 40 } },
    { type: "rectangle", id: "cache", x: 780, y: 460, width: 360, height: 180, strokeColor: "#2f9e44", backgroundColor: "#b2f2bb", label: { text: "Cache", fontSize: 40 }, step: 1 },
    { type: "rectangle", id: "db", x: 1400, y: 460, width: 360, height: 180, strokeColor: "#f08c00", backgroundColor: "#ffec99", label: { text: "Database", fontSize: 40 } },
    { type: "arrow", x: 520, y: 550, points: [[0, 0], [260, 0]], start: { id: "app" }, end: { id: "cache" } },
    { type: "arrow", x: 1140, y: 550, points: [[0, 0], [260, 0]], start: { id: "cache" }, end: { id: "db" }, label: { text: "miss", fontSize: 28 } },
    { type: "text", x: 960, y: 700, text: "hit: 2 ms", fontSize: 32, textAlign: "center", strokeColor: "#2f9e44", step: 2 },
    { type: "text", x: 1580, y: 700, text: "miss: 180 ms", fontSize: 32, textAlign: "center", strokeColor: "#f08c00", step: 2 },
  ] },
] });
```

Keep a diagram to about six boxes. A larger one belongs on two slides, or in a drawing of its own that you link from the notes. An arrow may only connect boxes on the same slide: Present cuts it off at the slide's edge.

## Big quote

A quote that carries the point by itself. One to three lines at 56 px, centered, with the source below it.

```js
await drawing.create("talks/layout-quote.excalidraw", { elements: [
  { type: "slide", name: "1 The hard part", notes: "Read the quote slowly. Then say that invalidation is the part we planned first.", elements: [
    { type: "line", x: 860, y: 340, points: [[0, 0], [200, 0]], strokeColor: "#1971c2", strokeWidth: 6 },
    { type: "text", x: 960, y: 520, text: "There are only two hard things in\nComputer Science: cache invalidation\nand naming things.", fontSize: 56, textAlign: "center", verticalAlign: "middle" },
    { type: "text", x: 1680, y: 760, text: "Phil Karlton", fontSize: 32, textAlign: "right", strokeColor: "#343a40" },
  ] },
] });
```

## Big number

One figure the audience should remember, with one line that says what it measures. Put the source in the footer.

```js
await drawing.create("talks/layout-number.excalidraw", { elements: [
  { type: "slide", name: "1 Peak page load", notes: "Pause after the number. Then say what it costs: slow pages lose about one order in fifteen at peak.", elements: [
    { type: "text", x: 960, y: 440, text: "1.8 s", fontSize: 240, textAlign: "center", verticalAlign: "middle", strokeColor: "#e03131" },
    { type: "text", x: 960, y: 640, text: "p95 page load at peak, before caching", fontSize: 40, textAlign: "center", verticalAlign: "middle" },
    { type: "text", x: 120, y: 950, text: "Source: production traces, 1 to 28 February", fontSize: 24, strokeColor: "#343a40" },
  ] },
] });
```

## Timeline

Dates or phases from left to right. A line, one dot per milestone, the date above and what happens below. Four milestones fit comfortably and six at most. Each milestone here shows on a step of its own.

```js
await drawing.create("talks/layout-timeline.excalidraw", { elements: [
  { type: "slide", name: "1 Rollout plan", notes: "Walk through the four weeks. [step] Week one adds the cache to one page. [step] Week two measures it. [step] Week three covers every product page. [step] Week four turns on invalidation from writes.", elements: [
    { type: "text", x: 120, y: 100, text: "Rollout plan", fontSize: 72 },
    { type: "line", x: 160, y: 560, points: [[0, 0], [1600, 0]], strokeColor: "#868e96", strokeWidth: 4 },
    { type: "ellipse", x: 240, y: 540, width: 40, height: 40, strokeColor: "#1971c2", backgroundColor: "#1971c2", step: 1 },
    { type: "text", x: 260, y: 500, text: "Week 1", fontSize: 40, textAlign: "center", verticalAlign: "bottom", step: 1 },
    { type: "text", x: 260, y: 620, text: "One page\ncached", fontSize: 32, textAlign: "center", step: 1 },
    { type: "ellipse", x: 673, y: 540, width: 40, height: 40, strokeColor: "#1971c2", backgroundColor: "#1971c2", step: 2 },
    { type: "text", x: 693, y: 500, text: "Week 2", fontSize: 40, textAlign: "center", verticalAlign: "bottom", step: 2 },
    { type: "text", x: 693, y: 620, text: "Measure\nhit rate", fontSize: 32, textAlign: "center", step: 2 },
    { type: "ellipse", x: 1107, y: 540, width: 40, height: 40, strokeColor: "#1971c2", backgroundColor: "#1971c2", step: 3 },
    { type: "text", x: 1127, y: 500, text: "Week 3", fontSize: 40, textAlign: "center", verticalAlign: "bottom", step: 3 },
    { type: "text", x: 1127, y: 620, text: "All product\npages", fontSize: 32, textAlign: "center", step: 3 },
    { type: "ellipse", x: 1540, y: 540, width: 40, height: 40, strokeColor: "#2f9e44", backgroundColor: "#2f9e44", step: 4 },
    { type: "text", x: 1560, y: 500, text: "Week 4", fontSize: 40, textAlign: "center", verticalAlign: "bottom", step: 4 },
    { type: "text", x: 1560, y: 620, text: "Invalidate\non write", fontSize: 32, textAlign: "center", step: 4 },
  ] },
] });
```

Spread the milestones evenly: with n of them between x 260 and 1560, each is `1300 / (n - 1)` px from the last. Keep each description to two lines of about 12 characters.

## Comparison grid

A table-like grid for options against criteria. Each cell is a rectangle with a `label`, which wraps and centers its text. `roughness: 0` keeps the grid lines straight. Mark the better answer in each row with the green pair, and keep cells to a few words.

```js
const cell = (id, x, y, width, text, colors = {}) => ({ type: "rectangle", id, x, y, width, height: 100, roughness: 0, strokeColor: "#868e96", backgroundColor: "#ffffff", ...colors, label: { text, fontSize: 36, strokeColor: "#1e1e1e" } });
const header = { strokeColor: "#1971c2", backgroundColor: "#a5d8ff" };
const better = { strokeColor: "#2f9e44", backgroundColor: "#b2f2bb" };
await drawing.create("talks/layout-grid.excalidraw", { elements: [
  { type: "slide", name: "1 Caching beats a bigger database", notes: "Read the rows from top to bottom. [step] Then give the verdict.", elements: [
    { type: "text", x: 120, y: 100, text: "Caching beats a bigger database", fontSize: 72 },
    cell("h0", 120, 260, 560, ""),
    cell("h1", 700, 260, 540, "Bigger database", header),
    cell("h2", 1260, 260, 540, "Read cache", header),
    cell("r1", 120, 380, 560, "Monthly cost"),
    cell("r1a", 700, 380, 540, "+$4,000"),
    cell("r1b", 1260, 380, 540, "+$300", better),
    cell("r2", 120, 500, 560, "Time to ship"),
    cell("r2a", 700, 500, 540, "Two weeks"),
    cell("r2b", 1260, 500, 540, "This sprint", better),
    cell("r3", 120, 620, 560, "Hot page p95"),
    cell("r3a", 700, 620, 540, "1.2 s"),
    cell("r3b", 1260, 620, 540, "0.2 s", better),
    cell("r4", 120, 740, 560, "Stale data risk"),
    cell("r4a", 700, 740, 540, "None", better),
    cell("r4b", 1260, 740, 540, "Up to 60 s"),
    { type: "text", x: 960, y: 900, text: "Cache first, and revisit the database in Q3", fontSize: 40, textAlign: "center", verticalAlign: "middle", strokeColor: "#2f9e44", step: 1 },
  ] },
] });
```

A helper function such as `cell` keeps a grid short and every cell the same. A label with empty text adds no label, so the top-left cell stays blank.
