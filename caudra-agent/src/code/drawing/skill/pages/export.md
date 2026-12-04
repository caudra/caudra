# Looking at slides and exporting them

`drawing.render` saves PNGs of slides for you to look at, and `drawing.export` writes a PDF or PNGs into the project for the user. Both draw the slides as Present shows them, in a throwaway tab of the browser that `caudra serve` runs, so both need a running `caudra serve` built with the web UI. Without one, both fail and say so. Then check the deck with `drawing.slides` alone, and ask the user to look at it in Present and to export it from the **Export** menu.

## Look at every slide

`drawing.slides` catches text too small, too many words and shapes past the edge. It cannot see text crossing a shape, an arrow through a label, a cramped corner or a color that does not read. Render the slides and look at them:

```js-fragment
const shots = await drawing.render("talks/why-we-cache.excalidraw");
return shots.map(({ number, title, path }) => `${number} ${title}: ${path}`);
```

It returns `[{ number, title, step, path, width, height }]`, one PNG per slide in the scratch directory, at most 20 slides a call. `number` is the slide's place in Present. Call `view_image` on each `path`, fix what looks wrong, and render again.

| Option | Effect |
|---|---|
| `slides` | only these slides, by their place in Present, such as `[3, 4]` |
| `step` | each slide as it looks at that step, from 0. The whole slide when left out |
| `theme` | `"dark"` draws the dark theme, `"light"` when left out |

```js-fragment
const deck = "talks/why-we-cache.excalidraw";
const changed = await drawing.render(deck, { slides: [3, 4] });
const before = await drawing.render(deck, { slides: [4], step: 0 });
const dark = await drawing.render(deck, { theme: "dark" });
return [...changed, ...before, ...dark].map((shot) => shot.path);
```

What to look for in each picture:

- Text that runs into another element, or crosses a shape's edge.
- An arrow through a label or another box.
- A crowded slide: too many elements, or less than 60 px between them.
- Content bunched in one corner while the rest of the slide is empty.
- A title in a different place than on the other slides.
- Colors that are hard to tell apart, or text that is hard to read on its fill.

## Export for the user

`drawing.export` writes to `to`, a path in the project, and asks to write it as the file tools do. A `.pdf` path writes a PDF with a page per slide and an outline of the slide titles. A folder, one that exists or a path ending in `/`, gets a PNG per page named `<nn>-<title>.png`. It returns `{ written, pages }`: the files, and each page's `number`, `title`, `step`, `width` and `height`.

```js-fragment
const deck = "talks/why-we-cache.excalidraw";
await drawing.export(deck, { to: "talks/why-we-cache.pdf" });
await drawing.export(deck, { to: "talks/why-we-cache-steps.pdf", steps: true });
await drawing.export(deck, { to: "talks/why-we-cache-handout.pdf", notes: true });
return await drawing.export(deck, { to: "talks/why-we-cache-png/", slides: [1, 2, 3] });
```

| Option | Effect |
|---|---|
| `to` | a `.pdf` file, a `.png` file for one page, or a folder for a PNG per page |
| `slides` | only these slides, by their place in Present |
| `steps` | a page per step of each slide, as the steps build it |
| `notes` | `true` makes a PDF handout: each slide above its speaker notes |
| `theme` | `"light"` or `"dark"` |

Exports skip hidden slides. A PDF of the whole deck suits sharing, the steps version suits readers who follow along on their own screen, and the handout suits the speaker and anyone who missed the talk. An export holds at most 200 pages.

## What the user does in the web UI

Tell the user where the deck is and how to show it:

- Open the `.excalidraw` file in the web UI and press **Present** to show the slides full screen. Arrow keys, Space and swipes move between slides, and holding the pointer still draws a laser trail.
- The **Export** menu downloads a PDF, a PDF with steps, a handout with notes, every slide as PNGs in a zip, or the slide on screen as a PNG.
