# Notes, steps, hidden slides and transitions

Four settings control how a deck plays. Caudra keeps them in each element's `customData.slide`, `drawing.read` shows them as `slide`, and `drawing.slides` checks them.

| Setting | On | Value |
|---|---|---|
| `notes` | a slide or frame | the speaker notes, with a `[step]` marker before each step's part |
| `step` | any element on a slide but a label | a whole number from 1 to 99, the step it first shows on |
| `hidden` | a slide or frame | `true` keeps it out of Present and exports |
| `transition` | a slide or frame | `fade`, `slide`, `zoom` or `none` |

## Speaker notes

Write the notes as the script of the talk: what the speaker says while the slide is up. Present's presenter view shows them beside the slide, and a handout export prints them under each slide.

- Two to five sentences, about 30 to 80 words a slide.
- Say what the slide does not: the reason, the story, the number spoken aloud, the answer to the question it raises.
- Never repeat the slide's text word for word. The audience reads faster than the speaker talks.
- End with a line that leads to the next slide, such as "So where does the time go?"

## Steps

An element with `step: n` first shows on the nth step of its slide. Elements without a step show with the slide. Elements with the same step appear together.

- Number the steps from 1 without gaps. A skipped number is a step that shows nothing, and `drawing.slides` reports it.
- A label shows with its shape, so set `step` on the shape. A `step` inside a `label` is refused.
- An arrow without a step shows from the latest step of the elements it binds, so it never points at nothing. Give it its own step only to show it later still.
- Text placed over a shape is an element of its own. Give it the shape's step to show them together.
- A slide takes no step. It shows from the start.

Use steps where order carries meaning: a diagram built box by box, a question before its answer, a before and an after. Keep to about five steps a slide. A slide that needs more is two slides.

`drawing.slides` gives each slide's `steps`, how many steps it takes to show all of it. `drawing.export` with `steps: true` gives each step a page of its own.

## `[step]` markers

Put `[step]` in the notes where each step starts, so the notes follow the steps. The text before the first marker goes with the slide as it first shows, and the text after the nth marker goes with step n:

```js
await drawing.create("talks/steps.excalidraw", { elements: [
  { type: "slide", id: "s-time", name: "1 Where the time goes", notes: "A page load has two parts. [step] The app itself takes 120 ms. [step] The database takes the rest, about 1.6 s at peak.", elements: [
    { type: "text", x: 120, y: 100, text: "Where the time goes", fontSize: 72 },
    { type: "rectangle", id: "app-time", x: 160, y: 400, width: 240, height: 160, strokeColor: "#1971c2", backgroundColor: "#a5d8ff", label: { text: "App\n120 ms", fontSize: 32 }, step: 1 },
    { type: "rectangle", id: "db-time", x: 440, y: 400, width: 1320, height: 160, strokeColor: "#e03131", backgroundColor: "#ffc9c9", label: { text: "Database 1.6 s", fontSize: 40 }, step: 2 },
  ] },
] });
```

Write one marker per step. More markers than steps is an issue `drawing.slides` reports. Fewer markers is allowed, but then the notes stop following the steps.

## Hidden slides

`hidden: true` keeps a slide in the drawing and out of Present and exports. Use it for backup slides: the detailed numbers, the answer to a question you expect, an appendix. Number them after the main deck, such as `"12 Backup: cost model"`. `drawing.slides` still lists them, with `hidden: true`.

## Transitions

`transition` names how the slide comes in: `fade`, `slide`, `zoom` or `none`. Pick one for the deck and leave most slides without one. A different one on section dividers marks a new part.

## Changing settings later

`drawing.update` changes one element's settings, and `null` removes one. A slide's id is the `id` you gave it, or the one `drawing.slides` lists. This continues the deck above:

```js
const deck = "talks/steps.excalidraw";
const { slides } = await drawing.slides(deck);
console.log(slides.map(({ number, id, title, steps }) => `${number} ${id} ${title}: ${steps} steps`));
await drawing.update(deck, "s-time", { notes: "Two parts. [step] The app takes 120 ms. [step] The database takes 1.6 s." });
await drawing.update(deck, "s-time", { transition: "fade" });
await drawing.update(deck, "s-time", { name: "1 The database takes most of the time" });
await drawing.add(deck, [
  { type: "slide", id: "s-backup", name: "2 Backup: query counts", hidden: true, notes: "Only if someone asks.", elements: [
    { type: "text", x: 120, y: 100, text: "Backup: query counts", fontSize: 72 },
    { type: "text", x: 160, y: 300, text: "• Product page: 14 queries", fontSize: 48 },
    { type: "text", x: 160, y: 420, text: "• Search page: 9 queries", fontSize: 48 },
  ] },
]);
return await drawing.slides(deck);
```

A new name renames the slide, and a new leading number moves it in the order. Steps change the same way: `{ step: 2 }` moves an element to the second step, and `{ step: null }` shows it from the start. Run `drawing.slides` after such a change, because moving one step can leave a gap.

`drawing.slides` names every issue it finds, such as skipped steps, extra `[step]` markers, text under 24 px or elements past the slide's edge. `help("drawing.slides")` lists them all.
