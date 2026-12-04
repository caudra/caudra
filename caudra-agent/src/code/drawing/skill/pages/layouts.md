# Slide layouts

Nine layouts cover most talks. Each one below is a complete call that runs as written. Each makes a deck of one slide, so its name starts with 1. Copy its `{ type: "slide", ... }` object into your own `drawing.create` call, then change the number and the words.

All coordinates count from the slide's top left on a 1920 by 1080 canvas:

| Area | Box |
|---|---|
| Title | text at x 120, y 100, 72 px |
| Content | x 120 to 1800, y 260 to 900 |
| Source line | text at x 120, y 950, 24 px |
| Margin for text | 120 px left and right, 80 px top and bottom. Shapes may run to the edge |

Things that hold for every layout:

- `x` and `y` of a text are where its alignment point goes. With `textAlign: "center"`, `x` is the middle of the line, and with `verticalAlign: "middle"`, `y` is the middle of the block. Centering a text on the slide is `x: 960` with `textAlign: "center"`.
- Text takes its color from `strokeColor`.
- `step` on an element makes it show from that step. A label shows with its shape. See `slide-decks/notes-and-steps`.

## Title

The first slide: the talk's title, one line on why it matters, and who is speaking.

```js
await drawing.create("talks/layout-title.excalidraw", { elements: [
  { type: "slide", name: "1 Why we cache", notes: "Introduce yourself. Say the talk takes six minutes and ends with one decision.", elements: [
    { type: "text", x: 960, y: 420, text: "Why we cache", fontSize: 96, textAlign: "center", verticalAlign: "middle" },
    { type: "line", x: 760, y: 510, points: [[0, 0], [400, 0]], strokeColor: "#1971c2", strokeWidth: 4 },
    { type: "text", x: 960, y: 590, text: "Faster pages without new servers", fontSize: 40, textAlign: "center", verticalAlign: "middle", strokeColor: "#343a40" },
    { type: "text", x: 960, y: 960, text: "Ada Lovelace · Platform team · March 2026", fontSize: 28, textAlign: "center", verticalAlign: "middle", strokeColor: "#343a40" },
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
const column = (x, heading, lines, strokeColor, backgroundColor, extra = {}) => [
  { type: "rectangle", x, y: 260, width: 800, height: 480, strokeColor, backgroundColor, ...extra },
  { type: "text", x: x + 60, y: 300, text: heading, fontSize: 48, strokeColor, ...extra },
  ...lines.map((text, index) => ({ type: "text", x: x + 60, y: 410 + 100 * index, text: `• ${text}`, fontSize: 40, ...extra })),
];
await drawing.create("talks/layout-columns.excalidraw", { elements: [
  { type: "slide", name: "1 Two ways to make reads fast", notes: "Both options make reads faster. [step] The cache costs far less and ships this sprint.", elements: [
    { type: "text", x: 120, y: 100, text: "Two ways to make reads fast", fontSize: 72 },
    ...column(120, "Bigger database", ["$4,000 more each month", "Two weeks to migrate", "Every query a bit faster"], "#e03131", "#ffc9c9"),
    ...column(1000, "Read cache", ["$300 more each month", "Ships this sprint", "Hot pages 10x faster"], "#2f9e44", "#b2f2bb", { step: 1 }),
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
const milestone = (x, week, text, step, color = "#1971c2") => [
  { type: "ellipse", x: x - 20, y: 540, width: 40, height: 40, strokeColor: color, backgroundColor: color, step },
  { type: "text", x, y: 500, text: week, fontSize: 40, textAlign: "center", verticalAlign: "bottom", step },
  { type: "text", x, y: 620, text, fontSize: 32, textAlign: "center", step },
];
await drawing.create("talks/layout-timeline.excalidraw", { elements: [
  { type: "slide", name: "1 Rollout plan", notes: "Walk through the four weeks. [step] Week one adds the cache to one page. [step] Week two measures it. [step] Week three covers every product page. [step] Week four turns on invalidation from writes.", elements: [
    { type: "text", x: 120, y: 100, text: "Rollout plan", fontSize: 72 },
    { type: "line", x: 160, y: 560, points: [[0, 0], [1600, 0]], strokeColor: "#868e96", strokeWidth: 4 },
    ...milestone(260, "Week 1", "One page\ncached", 1),
    ...milestone(693, "Week 2", "Measure\nhit rate", 2),
    ...milestone(1127, "Week 3", "All product\npages", 3),
    ...milestone(1560, "Week 4", "Invalidate\non write", 4, "#2f9e44"),
  ] },
] });
```

With n milestones between x 260 and 1560, each is `1300 / (n - 1)` px from the last. Keep each description to two lines of about 12 characters.

## Comparison grid

A table-like grid for options against criteria. Each cell is a rectangle with a `label`, which wraps and centers its text. `roughness: 0` keeps the grid lines straight. Mark the better answer in each row with the green pair, and keep cells to a few words.

```js
const cell = (x, y, width, text, colors = {}) => ({ type: "rectangle", x, y, width, height: 90, roughness: 0, strokeColor: "#868e96", backgroundColor: "#ffffff", ...colors, label: { text, fontSize: 36, strokeColor: "#1e1e1e" } });
const row = (y, texts, colors) => texts.map((text, column) => cell([120, 700, 1260][column], y, column ? 540 : 560, text, colors[column]));
const header = { strokeColor: "#1971c2", backgroundColor: "#a5d8ff" };
const better = { strokeColor: "#2f9e44", backgroundColor: "#b2f2bb" };
await drawing.create("talks/layout-grid.excalidraw", { elements: [
  { type: "slide", name: "1 Caching beats a bigger database", notes: "Read the rows from top to bottom. [step] Then give the verdict.", elements: [
    { type: "text", x: 120, y: 100, text: "Caching beats a bigger database", fontSize: 72 },
    ...row(260, ["", "Bigger database", "Read cache"], [{}, header, header]),
    ...row(370, ["Monthly cost", "+$4,000", "+$300"], [{}, {}, better]),
    ...row(480, ["Time to ship", "Two weeks", "This sprint"], [{}, {}, better]),
    ...row(590, ["Hot page p95", "1.2 s", "0.2 s"], [{}, {}, better]),
    ...row(700, ["Stale data risk", "None", "Up to 60 s"], [{}, better]),
    { type: "text", x: 960, y: 880, text: "Cache first, and revisit the database in Q3", fontSize: 40, textAlign: "center", verticalAlign: "middle", strokeColor: "#2f9e44", step: 1 },
  ] },
] });
```

Functions such as `cell`, `row` and `milestone` keep a slide short and its parts alike. A label with empty text adds no label, so the top-left cell stays blank.
