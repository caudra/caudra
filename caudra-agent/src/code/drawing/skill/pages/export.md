# Looking at slides and exporting them

`drawing.render` saves PNGs of slides for you to look at, and `drawing.export` writes a PDF or PNGs into the project for the user. Both draw the slides in a throwaway tab of the browser that a running `caudra serve` holds. When one fails because no `caudra serve` runs, tell the user to start it, which needs `[experimental] serve`, and check the deck with `drawing.slides` until then.

## Look at every slide

`drawing.slides` catches text too small, too many words and shapes past the edge. It cannot see text crossing a shape, an arrow through a label, a cramped corner or a color that does not read. Render the slides and look at them:

```js-fragment
const deck = "talks/why-we-cache.excalidraw";
const every = await drawing.render(deck);
const before = await drawing.render(deck, { slides: [4], step: 0 });
const dark = await drawing.render(deck, { slides: [1, 2], theme: "dark" });
return [...every, ...before, ...dark].map(({ number, step, path }) => `${number} step ${step}: ${path}`);
```

Each result is `{ number, title, step, path, width, height }`, one PNG in the scratch directory, where `number` is the slide's place in Present. `slides` takes those places, which `drawing.slides` lists as each slide's `position`; a hidden slide has none and never draws. A call draws at most 20 slides and refuses a longer deck without `slides`, so pass `slides` in batches for one. `step` draws each slide as it looks at that step, from 0, and `theme: "dark"` draws the dark theme. Call `view_image` on each `path`, fix what looks wrong, and render again.

What to look for in each picture:

- Text that runs into another element, or crosses a shape's edge.
- An arrow through a label or another box.
- A crowded slide: too many elements, or less than 60 px between them.
- Content bunched in one corner while the rest of the slide is empty.
- A title in a different place than on the other slides.
- Colors that are hard to tell apart, or text that is hard to read on its fill.

## Export for the user

`drawing.export` writes to `to`, a path in the project, and asks to write it as the file tools do. It returns `{ written, pages }`: the files, and each page's `number`, `title`, `step`, `width` and `height`.

```js-fragment
const deck = "talks/why-we-cache.excalidraw";
await drawing.export(deck, { to: "talks/why-we-cache.pdf" });
await drawing.export(deck, { to: "talks/why-we-cache-steps.pdf", steps: true });
await drawing.export(deck, { to: "talks/why-we-cache-handout.pdf", notes: true });
return await drawing.export(deck, { to: "talks/why-we-cache-png/", slides: [1, 2, 3] });
```

The folder in the last call gets a PNG per slide named `<nn>-<title>.png`, or `<nn>-<title>-<step>.png` with `steps: true`. Exports skip hidden slides and hold at most 200 pages. A PDF of the whole deck suits sharing, the steps version suits readers who follow along on their own screen, and the handout suits the speaker and anyone who missed the talk.
