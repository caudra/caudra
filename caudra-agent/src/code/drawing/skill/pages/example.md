# Example: a six-minute talk

"Why we cache" makes one case in six slides: the symptom, the number, the fix, the comparison and the plan. It uses five layouts from `slide-decks/layouts`, built by small functions so every slide shares its positions.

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
const gray = "#343a40";
const blue = { strokeColor: "#1971c2", backgroundColor: "#a5d8ff" };
const green = { strokeColor: "#2f9e44", backgroundColor: "#b2f2bb" };
const orange = { strokeColor: "#f08c00", backgroundColor: "#ffec99" };
const title = (text) => ({ type: "text", x: 120, y: 100, text, fontSize: 72 });
const centered = (y, text, fontSize, strokeColor = "#1e1e1e") => ({ type: "text", x: 960, y, text, fontSize, textAlign: "center", verticalAlign: "middle", strokeColor });
const footer = (text) => ({ type: "text", x: 120, y: 950, text, fontSize: 24, strokeColor: gray });
const bullets = (lines) => lines.map((text, index) => ({ type: "text", x: 160, y: 300 + 120 * index, text: `• ${text}`, fontSize: 48, step: index + 1 }));
const box = (id, x, text, colors, extra = {}) => ({ type: "rectangle", id, x, y: 460, width: 360, height: 180, ...colors, label: { text, fontSize: 40 }, ...extra });
const cell = (x, y, width, text, colors = {}) => ({ type: "rectangle", x, y, width, height: 90, roughness: 0, strokeColor: "#868e96", backgroundColor: "#ffffff", ...colors, label: { text, fontSize: 36, strokeColor: "#1e1e1e" } });
const row = (y, texts, colors) => texts.map((text, column) => cell([120, 700, 1260][column], y, column ? 540 : 560, text, colors[column]));
const milestone = (x, week, text, step, color = "#1971c2") => [
  { type: "ellipse", x: x - 20, y: 540, width: 40, height: 40, strokeColor: color, backgroundColor: color, step },
  { type: "text", x, y: 500, text: week, fontSize: 40, textAlign: "center", verticalAlign: "bottom", step },
  { type: "text", x, y: 620, text, fontSize: 32, textAlign: "center", step },
];

await drawing.create(deck, { elements: [
  { type: "slide", id: "s-title", name: "1 Why we cache", notes: "I am Ada from the platform team. In six minutes I want one decision from you: whether we build a read cache this month.", elements: [
    centered(420, "Why we cache", 96),
    { type: "line", x: 760, y: 510, points: [[0, 0], [400, 0]], strokeColor: "#1971c2", strokeWidth: 4 },
    centered(590, "Faster pages without new servers", 40, gray),
    centered(960, "Ada Lovelace · Platform team · March 2026", 28, gray),
  ] },
  { type: "slide", id: "s-problem", name: "2 Every page waits on the same query", notes: "Start with what users feel: slow product pages. [step] Each page load runs fourteen queries. [step] Eleven of them return the same rows for every visitor. [step] So the database repeats the same work all day.", elements: [
    title("Every page waits on the same query"),
    ...bullets(["The product page runs 14 queries", "11 of them return the same rows", "The database runs at 85% CPU"]),
    footer("Source: query log, product page, 1 to 28 February"),
  ] },
  { type: "slide", id: "s-number", name: "3 Peak page load is 1.8 s", notes: "Let the number sit for a moment. Our target is half a second. At this speed we lose about one order in fifteen at peak, which is the cost of doing nothing.", elements: [
    centered(440, "1.8 s", 240, "#e03131"),
    centered(640, "p95 page load at peak, target 0.5 s", 40),
    footer("Source: production traces, 1 to 28 February"),
  ] },
  { type: "slide", id: "s-fix", name: "4 A cache answers the repeated reads", notes: "Today the app asks the database for everything. [step] A cache in between keeps the rows that repeat. [step] A hit takes 2 ms. Only a miss still goes to the database.", elements: [
    title("A cache answers the repeated reads"),
    box("fix-app", 160, "App", blue),
    box("fix-cache", 780, "Cache", green, { step: 1 }),
    box("fix-db", 1400, "Database", orange),
    { type: "arrow", x: 520, y: 550, points: [[0, 0], [260, 0]], start: { id: "fix-app" }, end: { id: "fix-cache" } },
    { type: "arrow", x: 1140, y: 550, points: [[0, 0], [260, 0]], start: { id: "fix-cache" }, end: { id: "fix-db" }, label: { text: "miss", fontSize: 28 } },
    { type: "text", x: 960, y: 700, text: "hit: 2 ms", fontSize: 32, textAlign: "center", strokeColor: "#2f9e44", step: 2 },
    { type: "text", x: 1580, y: 700, text: "miss: 180 ms", fontSize: 32, textAlign: "center", strokeColor: "#f08c00", step: 2 },
  ] },
  { type: "slide", id: "s-compare", name: "5 Caching beats a bigger database", notes: "The other option is a bigger database. Compare them row by row. The only point where the database wins is stale data, and sixty seconds is fine for product pages. [step] So my proposal is cache first.", elements: [
    title("Caching beats a bigger database"),
    ...row(260, ["", "Bigger database", "Read cache"], [{}, blue, blue]),
    ...row(370, ["Monthly cost", "+$4,000", "+$300"], [{}, {}, green]),
    ...row(480, ["Time to ship", "Two weeks", "This sprint"], [{}, {}, green]),
    ...row(590, ["Hot page p95", "1.2 s", "0.2 s"], [{}, {}, green]),
    ...row(700, ["Stale data", "None", "Up to 60 s"], [{}, green]),
    { ...centered(880, "Cache first, and revisit the database in Q3", 40, "#2f9e44"), step: 1 },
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
const report = await drawing.slides(deck);
return { deckIssues: report.issues, slideIssues: report.slides.filter((slide) => slide.issues.length) };
```

Each slide has an `id`, so later calls can change it without looking it up. Every `[step]` marker has a step to go with it, and every slide stays under 40 words: the rest of the talk is in the notes.

## Look at it, then hand it over

Fix every issue the check returns, then render the deck and call `view_image` on each `path`:

```js-fragment
const shots = await drawing.render("talks/why-we-cache.excalidraw");
return shots.map(({ number, path }) => `${number}: ${path}`);
```

Tell the user the deck is in `talks/why-we-cache.excalidraw`. When they want a file, write one, such as a handout with the notes: `drawing.export(deck, { to: "talks/why-we-cache.pdf", notes: true })`.
