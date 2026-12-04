# Slides template

A 16:9 slide deck without any package. Each slide is one page. Presentations are Excalidraw decks by default, built with the `drawing` module of `code`. Load the `slide-decks` skill for them when the skill list has it. Use this template when the user asks for Typst.

Start from it, then edit the `data` block at the top of the new file and the slides below the layout:

```js
await typst.new("talks/settlement.typ", { template: "slides" });
```

The `data` block holds `title`, `speaker`, and `accent`. The title slide and every slide's footer read them. Each `#slide[Heading][...]` after the layout is one slide.

How it is built:

- `set page(paper: "presentation-16-9")` gives a 16:9 page. Slides need large text, so the base size is 24pt.
- `slide(title, body)` starts with `pagebreak(weak: true)`: a weak break never creates an empty page, so the first slide does not leave a blank page before it.
- The footer shows the slide number with `context counter(page).display()`. Reading a counter needs `context`.
- `grid` makes two-column slides. A `block` with `fill` and `inset` makes a highlighted box.

Adapting it:

- Keep every slide to one page. Long content runs onto an extra page without an error, so check with `typst.preview`.
- For 4:3 slides, use `paper: "presentation-4-3"`.
