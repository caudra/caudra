# Example: a six-minute talk

"Why we cache" makes one case in six slides: the symptom, the number, the fix, the comparison and the plan. It uses five layouts from `slide-decks/layouts`, notes with `[step]` markers, and steps on the slides where order matters.

## The outline

Write the titles first. Read alone, they tell the talk:

1. Why we cache
2. Every page waits on the same query
3. Peak page load is 1.8 s
4. A cache answers the repeated reads
5. Caching beats a bigger database
6. Four weeks to every product page

## The deck in one call

```js
const deck = "talks/why-we-cache.excalidraw";
const title = (text) => ({ type: "text", x: 120, y: 100, text, fontSize: 72 });
const footer = (text) => ({ type: "text", x: 120, y: 950, text, fontSize: 24, strokeColor: "#343a40" });
const cell = (id, x, y, width, text, colors = {}) => ({ type: "rectangle", id, x, y, width, height: 100, roughness: 0, strokeColor: "#868e96", backgroundColor: "#ffffff", ...colors, label: { text, fontSize: 36, strokeColor: "#1e1e1e" } });
const header = { strokeColor: "#1971c2", backgroundColor: "#a5d8ff" };
const better = { strokeColor: "#2f9e44", backgroundColor: "#b2f2bb" };
const milestone = (x, week, text, step, color = "#1971c2") => [
  { type: "ellipse", x: x - 20, y: 540, width: 40, height: 40, strokeColor: color, backgroundColor: color, step },
  { type: "text", x, y: 500, text: week, fontSize: 40, textAlign: "center", verticalAlign: "bottom", step },
  { type: "text", x, y: 620, text, fontSize: 32, textAlign: "center", step },
];

await drawing.create(deck, { elements: [
  { type: "slide", id: "s-title", name: "1 Why we cache", notes: "I am Ada from the platform team. In six minutes I want one decision from you: whether we build a read cache this month.", elements: [
    { type: "text", x: 960, y: 420, text: "Why we cache", fontSize: 96, textAlign: "center", verticalAlign: "middle" },
    { type: "line", x: 760, y: 510, points: [[0, 0], [400, 0]], strokeColor: "#1971c2", strokeWidth: 4 },
    { type: "text", x: 960, y: 590, text: "Faster pages without new servers", fontSize: 40, textAlign: "center", verticalAlign: "middle", strokeColor: "#343a40" },
    { type: "text", x: 960, y: 900, text: "Ada Lovelace · Platform team · March 2026", fontSize: 28, textAlign: "center", verticalAlign: "middle", strokeColor: "#343a40" },
  ] },

  { type: "slide", id: "s-problem", name: "2 Every page waits on the same query", notes: "Start with what users feel: slow product pages. [step] Each page load runs fourteen queries. [step] Eleven of them return the same rows for every visitor. [step] So the database repeats the same work all day.", elements: [
    title("Every page waits on the same query"),
    { type: "text", x: 160, y: 320, text: "• The product page runs 14 queries", fontSize: 48, step: 1 },
    { type: "text", x: 160, y: 440, text: "• 11 of them return the same rows", fontSize: 48, step: 2 },
    { type: "text", x: 160, y: 560, text: "• The database runs at 85% CPU", fontSize: 48, step: 3 },
    footer("Source: query log, product page, 1 to 28 February"),
  ] },

  { type: "slide", id: "s-number", name: "3 Peak page load is 1.8 s", notes: "Let the number sit for a moment. Our target is half a second. At this speed we lose about one order in fifteen at peak, which is the cost of doing nothing.", elements: [
    { type: "text", x: 960, y: 440, text: "1.8 s", fontSize: 240, textAlign: "center", verticalAlign: "middle", strokeColor: "#e03131" },
    { type: "text", x: 960, y: 640, text: "p95 page load at peak, target 0.5 s", fontSize: 40, textAlign: "center", verticalAlign: "middle" },
    footer("Source: production traces, 1 to 28 February"),
  ] },

  { type: "slide", id: "s-fix", name: "4 A cache answers the repeated reads", notes: "Today the app asks the database for everything. [step] A cache in between keeps the rows that repeat. [step] A hit takes 2 ms. Only a miss still goes to the database.", elements: [
    title("A cache answers the repeated reads"),
    { type: "rectangle", id: "fix-app", x: 160, y: 460, width: 360, height: 180, strokeColor: "#1971c2", backgroundColor: "#a5d8ff", label: { text: "App", fontSize: 40 } },
    { type: "rectangle", id: "fix-cache", x: 780, y: 460, width: 360, height: 180, strokeColor: "#2f9e44", backgroundColor: "#b2f2bb", label: { text: "Cache", fontSize: 40 }, step: 1 },
    { type: "rectangle", id: "fix-db", x: 1400, y: 460, width: 360, height: 180, strokeColor: "#f08c00", backgroundColor: "#ffec99", label: { text: "Database", fontSize: 40 } },
    { type: "arrow", x: 520, y: 550, points: [[0, 0], [260, 0]], start: { id: "fix-app" }, end: { id: "fix-cache" } },
    { type: "arrow", x: 1140, y: 550, points: [[0, 0], [260, 0]], start: { id: "fix-cache" }, end: { id: "fix-db" }, label: { text: "miss", fontSize: 28 } },
    { type: "text", x: 960, y: 700, text: "hit: 2 ms", fontSize: 32, textAlign: "center", strokeColor: "#2f9e44", step: 2 },
    { type: "text", x: 1580, y: 700, text: "miss: 180 ms", fontSize: 32, textAlign: "center", strokeColor: "#f08c00", step: 2 },
  ] },

  { type: "slide", id: "s-compare", name: "5 Caching beats a bigger database", notes: "The other option is a bigger database. Compare them row by row. The only point where the database wins is stale data, and sixty seconds is fine for product pages. [step] So my proposal is cache first.", elements: [
    title("Caching beats a bigger database"),
    cell("c-h0", 120, 260, 560, ""),
    cell("c-h1", 700, 260, 540, "Bigger database", header),
    cell("c-h2", 1260, 260, 540, "Read cache", header),
    cell("c-r1", 120, 380, 560, "Monthly cost"),
    cell("c-r1a", 700, 380, 540, "+$4,000"),
    cell("c-r1b", 1260, 380, 540, "+$300", better),
    cell("c-r2", 120, 500, 560, "Time to ship"),
    cell("c-r2a", 700, 500, 540, "Two weeks"),
    cell("c-r2b", 1260, 500, 540, "This sprint", better),
    cell("c-r3", 120, 620, 560, "Hot page p95"),
    cell("c-r3a", 700, 620, 540, "1.2 s"),
    cell("c-r3b", 1260, 620, 540, "0.2 s", better),
    cell("c-r4", 120, 740, 560, "Stale data"),
    cell("c-r4a", 700, 740, 540, "None", better),
    cell("c-r4b", 1260, 740, 540, "Up to 60 s"),
    { type: "text", x: 960, y: 900, text: "Cache first, and revisit the database in Q3", fontSize: 40, textAlign: "center", verticalAlign: "middle", strokeColor: "#2f9e44", step: 1 },
  ] },

  { type: "slide", id: "s-plan", name: "6 Four weeks to every product page", notes: "Here is the plan if you agree today. [step] Week one caches one page. [step] Week two measures the hit rate, and we stop if it is under 80 percent. [step] Week three covers every product page. [step] Week four clears entries on every write. Can we start on Monday?", elements: [
    title("Four weeks to every product page"),
    { type: "line", x: 160, y: 560, points: [[0, 0], [1600, 0]], strokeColor: "#868e96", strokeWidth: 4 },
    ...milestone(260, "Week 1", "One page\ncached", 1),
    ...milestone(693, "Week 2", "Measure\nhit rate", 2),
    ...milestone(1127, "Week 3", "All product\npages", 3),
    ...milestone(1560, "Week 4", "Invalidate\non write", 4, "#2f9e44"),
  ] },
] });
```

What the call shows:

- Each slide has an `id`, so later calls can change it without looking it up.
- Small functions (`title`, `footer`, `cell`, `milestone`) keep the slides alike and the call short.
- Every `[step]` marker has a step to go with it, and every step has a marker.
- No slide holds more than about 45 words. The rest of the talk is in the notes.

## Check the deck

```js
const deck = "talks/why-we-cache.excalidraw";
const report = await drawing.slides(deck);
const problems = report.slides.filter((slide) => slide.issues.length).map(({ number, title, issues }) => ({ number, title, issues }));
return { count: report.count, deckIssues: report.issues, problems };
```

Fix every issue, then run the check again until `deckIssues` and `problems` are both empty.

## Look at it

```js-fragment
const deck = "talks/why-we-cache.excalidraw";
const shots = await drawing.render(deck);
return shots.map(({ number, title, path }) => ({ number, title, path }));
```

Call `view_image` on each `path`. Look for text crossing a shape, arrows through labels, and slides that look crowded or lopsided, then fix them with `drawing.update`. To check one build, render a slide at a step, such as `drawing.render(deck, { slides: [4], step: 1 })`.

Then tell the user the deck is in `talks/why-we-cache.excalidraw` and that **Present** shows it. If they want a file, write one, such as a handout with the notes:

```js-fragment
await drawing.export("talks/why-we-cache.excalidraw", { to: "talks/why-we-cache.pdf", notes: true });
```
