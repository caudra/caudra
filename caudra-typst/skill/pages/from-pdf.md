# Rebuild a PDF as Typst

This page turns a PDF into a Typst document that the user can edit, with the same wording and a layout close to the original. It uses the `pdf` and `typst` modules of the `code` tool and the file tools. `help("pdf")` and `help("typst")` list every option.

Before you start, know the limits and tell the user about them:

- The result is a faithful rebuild. It is not pixel-identical: fonts, line breaks and spacing differ a little, and `pdf.diff` measures by how much.
- Each chunk of pages takes several rounds of compiling and comparing, so a long document costs many rounds. Rebuild the first 2 to 4 pages, show them, and ask the user before you continue.
- The rebuild is for documents the user may edit, such as their own reports, forms and letters. Do not rebuild a document to reproduce one the user has no rights to.

Positions and sizes from the `pdf` module are in points from the page's top-left corner, the same unit as Typst's `pt`.

## 1. Survey the PDF

```js
const doc = await pdf.info("original.pdf");
// { page_count: 12, pages: [{ page: 1, width: 595.28, height: 841.89, rotation: 0,
//   fonts: [{ name: "Times-Roman", kind: "Type1", embedded: true, bold: false, italic: false }, ...],
//   chars: 3120, image_coverage: 0, scanned: false }, ...], ... }
const sample = await pdf.text("original.pdf", { pages: "1-3", blocks: true });
const blocks = sample.pages.flatMap(p => p.blocks);
const margins = {
  left: Math.min(...blocks.map(b => b.x)),
  right: doc.pages[0].width - Math.max(...blocks.map(b => b.x + b.w)),
  top: Math.min(...blocks.map(b => b.y)),
  bottom: doc.pages[0].height - Math.max(...blocks.map(b => b.y + b.h)),
};
```

Read from the survey:

- Page size: 595.28 by 841.89 points is `"a4"`, 612 by 792 is `"us-letter"`. For any other size, write `width: 500pt, height: 700pt`.
- Margins: the extents of the text blocks on a few pages. A header or footer block sits outside the body margins, so leave it out of the top and bottom margins.
- Body text: the `font` and `size` most blocks share. Headings are the blocks with a larger size or `bold`.
- Line spacing: in `pdf.text` with `positions`, the distance between the `y` of two lines of one paragraph, minus about 0.7 times the font size, is Typst's `leading`.
- Columns: blocks that start at two different `x` values across the page mean two columns. The gutter is the space between the right edge of the left column and the `x` of the right one.
- Scanned pages: a page with `scanned: true` has its text only in an image. See [Scanned pages](#scanned-pages).

## 2. Set up the document

Start from `typst.new` when a template matches the document: `report` for a one-column document with headings, `paper` for a two-column paper. Otherwise write a blank `.typ` file with the file tools. Either way, put what you measured in `set` and `show` rules at the top, so the body holds only content:

```js
await typst.new("rebuild.typ", { template: "paper" });
```

```typst-fragment
// Measured from original.pdf: A4, body from x 72 to 523, text 10.5pt Times-Roman.
#set page(paper: "a4", margin: (left: 72pt, right: 72pt, top: 70pt, bottom: 80pt))
#set text(font: "Libertinus Serif", size: 10.5pt, lang: "en")  // substitutes Times-Roman
#set par(justify: true, leading: 0.6em, spacing: 0.9em, first-line-indent: 1em)
#set heading(numbering: "1.")
#show heading.where(level: 1): set text(size: 13pt)
#show heading: set block(above: 1.4em, below: 0.7em)

= Introduction
The body starts here.
```

Fonts: ask first for the family the PDF names, without its style suffix: `Garamond-Bold` is `font: "Garamond"` with `weight: "bold"`. A font installed on this machine or in the project's `fonts/` folder works. When `typst.check` warns `unknown font family`, the font is missing, so use the closest bundled font and note the substitution for the report:

| Font in the PDF | Bundled font |
|---|---|
| Times, Minion, Garamond, Georgia, other serif fonts | `Libertinus Serif` |
| Computer Modern, Latin Modern (LaTeX documents) | `New Computer Modern` |
| Courier, Consolas, other monospaced fonts | `DejaVu Sans Mono` |
| Helvetica, Arial and other sans-serif fonts | an installed sans-serif font, or one the user adds to `fonts/` |

No bundled font is sans-serif. When no sans-serif font is installed, ask the user for the font file or use a serif font and say so.

## 3. Rebuild a few pages at a time

Work on 2 to 4 pages at a time. Take the words from the text, and the layout from the images:

```js
const chunk = await pdf.text("original.pdf", { pages: "1-3", blocks: true, positions: true });
await pdf.render("original.pdf", { pages: "1-3" });
```

- Copy the wording exactly from `text` and `blocks`, never from memory or from the images. Join words that a hyphen split across two lines.
- Escape the characters that mean something in Typst markup: `\#`, `\$`, `\@`, `\<`, `\*`, `\_` and `` \` ``.
- `blocks` gives the order of paragraphs, headings and captions. `runs` gives exact positions, for tables and for text placed on its own.
- The images show what the text cannot: rules, boxes, colors, alignment, emphasis and figures.

## 4. Compare and fix

Compile the draft and compare its pages with the original's. `a_pages` and `b_pages` keep the comparison to the chunk:

```js
const built = await typst.compile("rebuild.typ");
if (built.errors.length) return built.errors;
const diff = await pdf.diff("original.pdf", "rebuild.pdf", { a_pages: "1-3", b_pages: "1-3" });
// { alignment: [{ a: 1, b: 1, a_size, b_size }, ...],
//   pages: [{ a: 2, b: 2, text_changes: [{ removed: "fi nal", added: "final" }],
//             omitted_text_changes: 0, boxes: [{ x: 72, y: 410, w: 451, h: 96 }], changed_ratio: 0.12 }],
//   changed_ratio: 0.07 }
```

- `text_changes` are words that differ. Fix them in the source, unless the only change is how the PDF stored a ligature or a hyphen.
- `boxes` are areas whose pixels differ. Look at one box on both sides with `pdf.render("original.pdf", { pages: 2, ppi: 144 })` and `typst.preview("rebuild.typ", { pages: "2", ppi: 144 })`.
- A box that starts at a line and runs to the bottom of the page means the line breaks or spacing drifted from there. Fix the first box on a page first: the boxes below it often go away with it.
- A page on one side only, with `null` on the other side in `alignment`, means content moved onto another page. Check the spacing and the page margins.
- Lines that sit even 1pt off differ in their pixels, so dense text where every line drifts a little boxes the whole text area. To find where the drift starts, read `pdf.text` with `positions` for the same page of both PDFs and compare the `y` of each line.

Repeat until `changed_ratio` stops falling, or for about 3 rounds a chunk, then move to the next chunk. When a round raises `changed_ratio`, undo that round's edits: a change that shifts every line below it makes the whole rest of the page differ. Text set in a substituted font never matches pixel for pixel, so do not spend rounds on the last few percent.

## 5. Finish and report

Call `typst.check` and fix every error and warning, then `typst.compile` the whole document and compare it once more with `pdf.diff`. Tell the user what the rebuild approximates:

- Each font that was substituted, and by which font.
- Figures placed as images or cut from the original PDF, and figures redrawn.
- Math transcribed from the page images.
- Scanned pages, whose text was read from images and may hold reading mistakes.
- The final `changed_ratio`, and the pages that still differ most.

## Columns

`set page(columns: 2)` sets the whole body in two columns. A title or an abstract across both columns is a floating `place` with `scope: "parent"`. Match the gutter you measured, and use `colbreak()` where the original ends a column early:

```typst-fragment
#set page(paper: "us-letter", margin: 54pt, columns: 2)
#set columns(gutter: 18pt)
#place(top + center, float: true, scope: "parent", clearance: 18pt)[
  #text(size: 16pt, weight: "bold")[A Two-Column Title]
]

= First section
#lorem(60)
#colbreak()
= Second section
#lorem(40)
```

For a short part in columns inside a one-column page, use `columns(2)[...]` instead.

## Tables

Read the column widths from the `x` of the first run in each column. Each width is the distance to the next column's `x`, and the last one ends at the table's right edge. Copy only the rules the original draws:

```typst-fragment
// Columns start at x 72, 210 and 330. The table ends at x 523.
#table(
  columns: (138pt, 120pt, 193pt),
  align: (left, right, left),
  stroke: none,
  inset: (x: 4pt, y: 3pt),
  table.hline(),
  table.header([*Item*], [*Amount*], [*Note*]),
  table.hline(stroke: 0.5pt),
  [Rent], [1,200.00], [Paid in advance],
  [Power], [84.10], [Estimate],
  table.hline(),
)
```

When the columns fill the text width, `(1fr, auto, 2fr)` or ratios such as `(30%, 25%, 45%)` keep the table right after a margin change.

## Math

The text of an equation in a PDF comes out as loose symbols in the wrong order, so rebuild math from the page images. Render the page at a higher resolution, such as `pdf.render("original.pdf", { pages: 4, ppi: 200 })`, and write each equation in Typst math. Load `typst/math` for the syntax. Compare the result as for text, and list the transcribed equations in the report so the user can check them.

## Images

`pdf.images` writes the raster images of one page, with the box each fills on the page. Place each image with the width it had:

```js
const images = await pdf.images("original.pdf", { page: 3, out: "figures" });
// [{ file: "figures/original-p3-1.png", x: 72, y: 140, w: 240, h: 180, width_px: 1200, height_px: 900 }]
```

Then write `#figure(image("figures/original-p3-1.png", width: 240pt), caption: [...])` with the caption the original shows. An image that is a page background or a logo in a header belongs in `set page(background: ...)` or the header.

## Vector figures

Charts and diagrams drawn with lines and text are vector graphics, which `pdf.images` does not write. Redraw a simple one, such as boxes with arrows or a small bar chart, with CeTZ, reading the coordinates from `pdf.text` positions and the page images:

```typst-package
#import "@preview/cetz:0.5.3": canvas, draw

#canvas({
  import draw: *
  rect((0, 0), (1, 2), fill: luma(200))
  rect((1.5, 0), (2.5, 3.2), fill: luma(200))
  rect((3, 0), (4, 1.4), fill: luma(200))
  line((-0.2, 0), (4.2, 0))
  content((0.5, -0.4), [2024])
  content((2, -0.4), [2025])
  content((3.5, -0.4), [2026])
})
```

CeTZ is a Typst Universe package. The first `typst` call that imports it asks the user to allow the download. Until then it is not available, and in read-only or plan mode it never is.

For a complex figure, place that part of the original page as an image instead. Typst reads PDF files as images, and a box with `clip: true` keeps only the figure's area:

```typst-fragment
// Shows the area (x, y, w, h) of a page of a PDF, as vector graphics.
#let crop(file, page, page-width, x, y, w, h) = box(width: w, height: h, clip: true)[
  #place(top + left, dx: -x, dy: -y, image(file, page: page, width: page-width))
]

#figure(
  crop("original.pdf", 1, 595.28pt, 72pt, 140pt, 451pt, 210pt),
  caption: [A chart from page 1 of the original.],
)
```

Give `crop` the page's width from `pdf.info` and the figure's box from the page image or from `pdf.text` positions. Keep the original PDF in the project for this. It does not work for a PDF that needs a password, or when `typst.compile` is given a `standard`. Do not crop text that the user will want to edit.

## Headers and footers

A block that repeats at the same place on every page, such as a running title or a page number, belongs in the page's header or footer, written once:

```typst-fragment
#set page(
  paper: "a4",
  margin: (x: 72pt, top: 80pt, bottom: 80pt),
  header: align(right, text(size: 9pt)[Annual Report 2026]),
  footer: context align(center, text(size: 9pt, counter(page).display("1"))),
)

#lorem(40)
```

`header-ascent` and `footer-descent` in `set page` move them closer to or further from the body. When the first page has no header, write `header: context if here().page() > 1 [...]`.

## Scanned pages

A page with `scanned: true` in `pdf.info` holds its words only in an image, so `pdf.text` returns little or nothing. Render it at 150 to 200 ppi and read the text from the image. Check names, numbers and dates twice, since there is no text to compare with: `pdf.diff` still compares the pixels. Say plainly in the report which pages were scanned and that their text was read from images and may hold mistakes.
