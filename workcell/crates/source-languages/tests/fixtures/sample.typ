// A short report on canvas rendering, written against Typst 0.14.
#import "@preview/cetz:0.3.4": canvas, draw
#import "theme.typ": palette, spacing as gap
#import "theme.typ"

/// The page, text and heading setup every report shares.
///
/// - title (content): The title printed above the body.
/// - authors (array): Names listed under the title.
#let report(title: none, authors: (), body) = {
  set document(title: title, author: authors)
  set page(paper: "a4", margin: (x: 2cm, y: 2.5cm), numbering: "1")
  set text(font: "Libertinus Serif", size: 11pt, lang: "en")
  set heading(numbering: "1.1")
  show heading.where(level: 1): it => block(above: 1.4em, below: 1em, it)
  show link: underline

  align(center)[
    #text(1.6em, weight: "bold", title)
    #v(0.6em)
    #authors.join(", ")
  ]
  body
}

/// A coloured box around a remark.
#let note(kind: "info", body) = {
  let fill = palette.at(kind, default: luma(240))
  block(fill: fill, inset: gap, radius: 4pt, width: 100%, body)
}

#let accent = rgb("#1f6feb")
#let (columns, gutter) = (2, 12pt)
#let shout = word => upper(word) + "!"
#let pending

#show: report.with(
  title: [Rendering a *canvas*],
  authors: ("Ada Lovelace", "Alan Turing"),
)

= Introduction <intro>
A canvas holds _shapes_ and *layers*. The `draw` module renders them, and
@results compares the two backends. See also @intro.

#note(kind: "warning")[The numbers below come from one machine.]

== Shapes
- A rectangle has a width and a height.
- A circle has a radius $r$, so its area is $A = pi r^2$.
+ Numbered steps run in order.
/ Layer: A group of shapes drawn together.

The total cost of drawing $n$ shapes is
$ T(n) = sum_(i=1)^n c_i + O(log n) $ <cost>

#figure(
  canvas({
    import draw: *
    rect((0, 0), (2, 1), fill: accent.lighten(60%))
    circle((3, 0.5), radius: 0.5)
  }),
  caption: [Two shapes on one canvas.],
) <shapes>

== Results <results>
#let rows = (
  ("raster", 12.4, 3),
  ("vector", 8.1, 5),
)

#table(
  columns: (auto, 1fr, 1fr),
  table.header[*Backend*][*Time (ms)*][*Layers*],
  ..rows.map(((name, time, layers)) => (name, str(time), str(layers))).flatten(),
)

#for (index, row) in rows.enumerate() [
  + Backend #row.at(0) took #row.at(1) ms #if index == 0 [(baseline)].
]

#let fastest = rows.sorted(key: row => row.at(1)).first()
The fastest backend is #fastest.at(0), #shout("vector").

#context {
  let count = counter(heading).get().first()
  [This report has #count top-level sections.]
}

```rust
fn main() {
    println!("rendered");
}
```

/* The appendix lives in its own file so drafts can leave it out. */
#include "appendix.typ"
