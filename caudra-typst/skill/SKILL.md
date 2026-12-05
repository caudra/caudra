---
name: typst
description: Write Typst 0.15.1 documents and compile them to PDF, PNG or SVG with the `typst` module of the code tool. Use for reports, letters, invoices, CVs, papers, Typst decks when the user asks for Typst, any PDF or typesetting work, converting LaTeX or Markdown to PDF, and rebuilding a PDF as an editable Typst document. Load before writing the first `.typ` file.
---

# Typst

Caudra compiles Typst 0.15.1 on this machine. Typst is not LaTeX: it has no backslash commands and no preamble, and tables, figures, bibliographies and math need no package. Most mistakes are LaTeX habits written into Typst, so read the sections on modes, math and common mistakes before writing.

Caudra ships templates, each a complete document that compiles as it is. `typst.new` writes one into the project, with the values a document changes (names, dates, items, colors) in a `data` block at the top of the file. Each skill page tells what a template's `data` holds and how to adapt it:

| Template | Page | Contents |
|---|---|---|
| `report` | `typst/report` | Title page, table of contents, numbered headings, figure, table, equation, footnote, bibliography |
| `letter` | `typst/letter` | Business letter with sender block, recipient, subject, signature, footer |
| `invoice` | `typst/invoice` | Line items from an array, totals and tax computed in code, money formatting |
| `cv` | `typst/cv` | One-page CV with styled section headings and dated entries |
| `slides` | `typst/slides` | 16:9 slide deck without packages, one slide per page |
| `paper` | `typst/paper` | Two-column academic paper with spanning title and abstract, numbered equations, references |
| `math` | `typst/math` | Math cheat sheet: every common construct with its LaTeX equivalent |

To rebuild an existing PDF as a Typst document the user can edit, load `typst/from-pdf`.

`typst.templates()` lists these and any templates the user keeps in the `typst-templates/` folder of the Caudra config folder or the project keeps in `.caudra/typst-templates/`. A project template replaces a user template of the same name, which replaces a builtin one.

## Workflow

The calls are in the `typst` module of the `code` tool, and `help("typst")` lists every option.

1. Start from a template with `typst.new`, or write the main `.typ` file with the file tools when no template fits.
2. Edit the `data` block, and the body when the template has one, with the file tools.
3. Call `typst.check` and fix every error and every warning. An unknown font is only a warning, and the text falls back to another font.
4. Call `typst.preview` and look at the pages. Look for text running off the page or into other text, a table wider than the page, blank pages, content pushed onto an extra page, and cramped or uneven spacing.
5. Call `typst.compile` to write the PDF, or PNG or SVG pages.
6. Edit and repeat until the pages look right.

```js
await typst.templates();
// { templates: [{ name: "cv", description: "...", source: "builtin" }, ...], skipped: [] }
await typst.new("report.typ", { template: "report" });
// { files: ["report.typ"], main: "report.typ" }

const checked = await typst.check("report.typ");
// { pages: 6, warnings: [], errors: [] }
// each diagnostic is { file, line, column, message, hints, trace }
if (checked.errors.length || checked.warnings.length) return checked;

await typst.preview("report.typ", { pages: "1-3" });
// { pages: 6, shown: [1, 2, 3], warnings: [], errors: [] }, then the three pages as images

await typst.compile("report.typ");
// { out: "report.pdf", pages: 6, warnings: [], errors: [] }
await typst.compile("report.typ", { format: "png", pages: "1", ppi: 200, out: "cover.png" });
// { out: ["cover.png"], pages: 6, warnings: [], errors: [] }
await typst.compile("slides.typ", { format: "svg", out: "slides/{0p}.svg" });
await typst.compile("invoice.typ", { inputs: { client: "Bluefin" }, standard: "pdf/a-2b" });
```

- `typst.new` copies the template's files into the folder of the path given, and the template's starting file becomes that path. It never replaces a file: when one is already there, it creates nothing.
- A document with errors writes nothing, and `out` is `null`.
- `trace` lists up to 4 `file:line` places an error passed through. For an error in an included chapter or a package, it names the line of your file that led there.
- `check` makes no PDF or images, so it is quicker than `compile` or `preview`.
- PNG and SVG write one file per page. With more than one page, `out` needs `{p}` or `{0p}` where the page number goes.
- `preview` shows at most 8 pages per call: the first 8 of the pages asked for. Pass `pages` to look at the rest. One `code` run shows at most 20 images, so preview long documents over several runs.
- `inputs` holds strings, which the document reads as `sys.inputs.at("client", default: "...")`.
- PDF/UA (`standard: "pdf/ua-1"`) needs `#set document(title: ...)` and alt text on every image: `image("x.png", alt: "...")`.
- Paths in a document are relative to the file that names them, and a path starting with `/` starts at the project root. Use forward slashes on every platform.
- Built-in fonts: New Computer Modern for text, New Computer Modern Math for math, Libertinus Serif, and DejaVu Sans Mono for raw text. Fonts installed on the system or for the user, and fonts in the project's `fonts/` folder, work too. Name another font only if `typst.check` gives no "unknown font family" warning for it.
- Importing a Typst Universe package (`#import "@preview/name:1.2.3"`) asks the user once before the first download, and also fetches the packages it imports. In read-only or plan mode nothing is downloaded, and a package not yet cached is an error. Tables, figures, bibliographies, math, slides and page layouts need no package, so prefer the built-in features.

## The three modes

A Typst file starts in markup mode. `#` switches to code for one expression, and `$` switches to math.

| Mode | Entered with | Example |
|---|---|---|
| Markup | the file itself, or `[...]` in code | `Hello *world*` |
| Code | `#` in markup, or `{...}` in code | `#let n = 3`, `#calc.pow(2, n)` |
| Math | `$...$` | `$x^2$` inline, `$ x^2 $` display |

In markup, every function call, variable, and keyword needs `#`: write `#pagebreak()`, `#v(1em)`, `#name`. Inside code (after `#`, inside `{...}`, or in function arguments) no `#` is used. Inside a content block `[...]` you are back in markup and need `#` again.

## Markup

```typst-fragment
#set heading(numbering: "1.")

= Heading level 1
== Heading level 2

*bold*, _italic_, `inline code`, #underline[underlined], #strike[struck], #smallcaps[Small Caps]
#text(fill: red)[red text], #text(size: 14pt, weight: "bold")[big bold], #highlight[marked]

- bullet item
  - nested by indentation
+ numbered item
+ another numbered item
/ Term: description list item

#link("https://typst.app")[link text] or a bare URL: https://typst.app
Line break with a backslash \
and a new paragraph after a blank line.

Labels and references: see @setup. Footnote.#footnote[Footnote text.]

== Setup <setup>

Dashes: en dash -- em dash --- and a non-breaking~space.
Escape special characters with a backslash: \# \$ \* \_ \@ \< \\ and \u{2713}.
// line comment
/* block comment */
```

Raw blocks use Markdown fences: three backticks, a language tag, a newline, the code, and three closing backticks. Put whitespace after the tag; `c++` is not a valid tag (use `cpp`), and a tag that is not a valid identifier triggers a warning.

## Code

```typst-fragment
#let name = "Ada"
#let items = ("pen", "ink", "paper")          // array
#let one = ("solo",)                          // one-element array needs the trailing comma
#let person = (name: "Ada", born: 1815)       // dictionary; empty dictionary is (:)
#let greet(who, greeting: "Hello") = [#greeting, #who!]

#greet(name) #greet("Bob", greeting: "Hi") \
#person.name was born in #person.born. \
#items.len() items: #items.join(", ", last: " and "). \
#if person.born < 1900 [Historical.] else [Modern.] \
#for item in items [- #item \ ]
#let total = items.map(s => s.len()).sum()
Total letters: #total, rounded half: #calc.round(total / 2, digits: 1). \
#{
  let parts = ()
  for i in range(1, 4) { parts.push(str(i * i)) }
  parts.join(" + ")
}
```

- `none` and `auto` are values. `auto` means "default behavior".
- Strings use `"..."`, content uses `[...]`. Convert numbers with `str(n)` or by inserting them into content: `[#n]`.
- A function's last content argument can follow the call: `#text(fill: blue)[hi]` equals `#text(fill: blue, [hi])`. Several trailing blocks pass several arguments: `#grid(columns: 2)[a][b]`.
- `..array` spreads an array into arguments: `#table(columns: 2, ..cells)`.
- `f.with(a: 1)` returns `f` with arguments pre-applied.
- Split a document with `#include "chapter1.typ"` or share definitions with `#import "lib.typ": helper, other`.

## Set and show rules

A `set` rule changes the default arguments of an element for the rest of the current scope (the file, or the enclosing `[...]` or `{...}`). A `show` rule restyles or replaces an element.

```typst-fragment
#set text(font: "Libertinus Serif", size: 11pt, lang: "en")
#set par(justify: true)
#set heading(numbering: "1.1")

#show heading: set text(fill: rgb("#1f4e79"))                // show-set: style one element type
#show heading.where(level: 1): it => {                       // transform: rebuild the element
  pagebreak(weak: true)
  block(below: 1em, text(size: 18pt, it))
}
#show link: underline
#show "Typst": name => text(weight: "bold", name)            // replace text matches

= Introduction
Typst set and show rules, see #link("https://typst.app/docs")[the docs].

#[
  #set text(fill: gray)
  This paragraph is gray; the set rule ends with the brackets.
]
```

Inside a transforming show rule, `it` is the element: use `it` to keep its default look, or fields such as `it.body`, `it.level`, `it.numbering`. A show rule with `it.body` drops the heading number; keep `it` or add `counter(heading).display(it.numbering)` yourself.

A template is a function that takes the document body and applies rules to it. Apply it to everything that follows with `#show: template.with(...)`:

```typ
#let article(title: none, author: none, body) = {
  set document(title: title, author: author)
  set page(paper: "a4", margin: 2.5cm, numbering: "1")
  set text(font: "Libertinus Serif", size: 11pt)
  set par(justify: true)
  set heading(numbering: "1.")
  align(center, text(size: 20pt, weight: "bold", title))
  align(center, author)
  body
}

#show: article.with(title: "On Templates", author: "Ada Lovelace")

= Introduction
Everything after the show rule is passed to `article` as `body`.
```

## Page, text, and paragraphs

```typst-fragment
#set page(
  paper: "a4",                        // "us-letter", "a5", "presentation-16-9", ...
  margin: (x: 2.5cm, y: 2cm),         // or 2cm, or (top: .., bottom: .., left: .., right: ..)
  numbering: "1 / 1",                 // "1", "i", "1 / 1" shows "page / total"
  number-align: center,
  header: align(right, text(size: 9pt)[Draft]),
  footer: context align(center, counter(page).display("1")),  // a custom footer replaces numbering
  columns: 1,
  fill: none,
  flipped: false,                     // true for landscape
)
#set text(font: "New Computer Modern", size: 11pt, lang: "en", hyphenate: true)
#set par(justify: true, leading: 0.65em, spacing: 1.2em, first-line-indent: 0pt)
#set document(title: [Report], author: "Ada Lovelace")

Body text.
```

`set page` in the middle of a document starts a new page. It is not allowed inside a box, block, grid, or table. Paragraph spacing is `par(spacing: ...)`; line spacing within a paragraph is `par(leading: ...)`. Indent first lines with `first-line-indent: 1em`.

## Structure: headings, outline, figures, tables, footnotes

```typst-fragment
#set heading(numbering: "1.1")
#set math.equation(numbering: "(1)")

#outline()                                                   // table of contents
#outline(title: [Tables], target: figure.where(kind: table)) // list of tables

= Results <results>

See @tab:scores in @results, and @fig:box.#footnote[A footnote.]

#figure(
  rect(width: 60%, height: 2cm, fill: luma(230)),            // or image("plot.png", width: 80%)
  caption: [A placeholder figure.],
) <fig:box>

#figure(
  table(
    columns: (1fr, auto, auto),                              // or columns: 3
    align: (left, right, right),                             // per column, or one value for all
    stroke: 0.5pt + luma(180),                               // none for no lines
    fill: (x, y) => if y == 0 { luma(230) },                 // header row background
    inset: 6pt,
    table.header([*Name*], [*Score*], [*Rank*]),
    [Ada], [98], [1],
    [Bob], [91], [2],
    table.cell(colspan: 2)[*Mean*], [94.5],
    table.hline(),
  ),
  caption: [Scores.],
) <tab:scores>
```

- Cells are filled row by row, so the number of cells should be a multiple of `columns`.
- `table.header(...)` repeats on every page. `table.cell(colspan: 2, rowspan: 2, fill: ..., align: ...)` overrides one cell. `table.hline()` and `table.vline()` draw single rules.
- Build rows from data with spreading: `..rows.map(r => (r.name, str(r.score))).flatten()`.
- A reference needs a numbered target: headings need `set heading(numbering: ...)` and equations need `set math.equation(numbering: ...)`. Figures are numbered by default. The reference already prints its supplement ("Figure 2", "Section 3"), so do not write "Figure @fig:x".
- Images: `image("photo.jpg", width: 50%, height: auto, fit: "contain", alt: "...")`. PNG, JPEG, GIF, WebP, SVG, and PDF are supported.

## Bibliography

```typst-fragment
Typst was designed by Mädje @madje2022. With a page: #cite(<madje2022>, supplement: [p. 7]).
Prose form: #cite(<madje2022>, form: "prose") showed it.

#bibliography(
  bytes("@mastersthesis{madje2022,
    title = {A Programmable Markup Language for Typesetting},
    author = {Mädje, Laurenz},
    school = {Technische Universität Berlin},
    year = {2022},
  }"),
  style: "apa",
)
```

In a project, pass a file: `#bibliography("refs.bib")` (BibTeX) or `#bibliography("refs.yaml")` (Hayagriva YAML). Cite with `@key` or `#cite(<key>)`, never `#cite("key")`. Every cited key must exist, and the bibliography lists only cited entries unless `full: true`. Common styles: `"ieee"` (default), `"apa"`, `"mla"`, `"chicago-author-date"`, `"chicago-notes"`, `"harvard-cite-them-right"`, `"nlm-citation-sequence"` (formerly `"vancouver"`), `"nature"`. A renamed style still works but warns.

## Layout

```typst-fragment
#align(center)[Centered] #align(right)[Right]
#v(1cm) #h(1fr) Right-aligned by a flexible gap.

#grid(
  columns: (1fr, 2fr),            // fr shares remaining space; auto fits content
  column-gutter: 1em,
  row-gutter: 0.5em,
  [Left], [Right],
)
#block(width: 100%, fill: luma(240), inset: 10pt, radius: 4pt, stroke: 0.5pt)[A box on its own lines.]
Inline #box(fill: yellow, inset: 2pt)[box] in a line.
#stack(dir: ltr, spacing: 1em, rect(width: 1cm), circle(radius: 0.5cm), square(size: 1cm))
#columns(2, gutter: 1em)[First column. #colbreak() Second column.]
#place(top + right, dx: -1cm, dy: 1cm)[Placed without affecting layout]
#pad(x: 2em)[Indented on both sides]
#line(length: 100%, stroke: 0.5pt + gray)
#pagebreak()
Next page.
```

`block` is block-level and can break across pages (`breakable: false` keeps it together); `box` sits inside a line. `place(..., float: true)` floats to the top or bottom; add `scope: "parent"` to span all columns.

Units: `pt`, `mm`, `cm`, `in`, `em` (relative to font size), `%` (relative to the container), `fr` (fraction of remaining space), and angles in `deg`. Lengths can be added: `50% + 1cm`. Colors: named (`red`, `blue`, `gray`, `navy`, `teal`, ...), `rgb("#1f4e79")`, `rgb(31, 78, 121)`, `luma(240)` for grays, `cmyk(0%, 50%, 100%, 0%)`, and modifiers `blue.lighten(80%)`, `red.darken(20%)`, `blue.transparentize(50%)`. A stroke combines thickness and paint: `1pt + red`, or `(paint: red, thickness: 1pt, dash: "dashed")`.

## Context, counters, and state

Anything that depends on where it ends up in the document (the page number, a counter value, the current font, a query for other elements) must be inside `context`.

```typst-fragment
#set heading(numbering: "1.")
#let reviewed = state("reviewed", 0)

= Chapter
#reviewed.update(n => n + 1)
Page #context counter(page).display() of #context counter(page).final().first().
Current heading number: #context counter(heading).display().
Reviewed so far: #context reviewed.get(); in total: #context reviewed.final().
#context {
  let headings = query(heading)
  [This document has #headings.len() heading(s), and this text is on page #here().page().]
}

#let theorem = counter("theorem")
#let thm(body) = block[*Theorem #theorem.step()#context theorem.display().* #body]
#thm[Every bounded monotone sequence converges.]
```

`counter(...).step()` and `.update(...)` return content: place them in the document, as above. `measure(content)` also needs `context`.

## Data loading

```typst-fragment
#let data = json(bytes("{\"name\": \"Widget\", \"price\": 9.5}"))
#let rows = csv(bytes("item,qty\npen,2\nink,1"), row-type: dictionary)
#data.name costs #data.price; first row: #rows.first().item × #rows.first().qty.
```

With files: `json("data.json")`, `csv("data.csv")` (an array of rows, each an array of strings; `row-type: dictionary` keys rows by the header), `yaml("data.yaml")`, `toml("data.toml")`, `xml("data.xml")`, and `read("notes.txt")` for a plain string. CSV values are strings: convert with `int(...)` or `float(...)` before computing. The `.decode` functions (`json.decode`, ...) were removed in 0.15; pass `bytes(...)` to `json`, `csv`, and the others instead.

## Diagrams with CeTZ

For diagrams such as flowcharts, with shapes, labels and arrows placed by coordinates, use the CeTZ package at this exact version:

```typst-package
#import "@preview/cetz:0.5.3": canvas, draw

#canvas({
  import draw: *
  rect((0, 0), (3, 1), name: "draft")
  content("draft", [Draft])
  rect((5, 0), (8, 1), name: "review")
  content("review", [Review])
  line("draft.east", "review.west", mark: (end: ">"))
  circle((4, -2), radius: 0.6, name: "done")
  content("done", [Done])
  line("review.south", "done.east", mark: (end: ">"))
})
```

Coordinates are in centimeters, with y pointing up. `name` names a shape, and `"draft.east"` or `"done.north"` is a point on its edge.

CeTZ is a Typst Universe package, not part of Caudra. The first `typst` call that imports it asks the user once to download CeTZ, and also fetches the package CeTZ imports. Later calls read both from Caudra's cache without asking. Until it is cached, it is not available offline or in read-only or plan mode. For a table or a figure with only lines and text, the built-in `table`, `grid`, `rect` and `line` need no download.

## Math

Load `typst/math` for the full cheat sheet.

- `$x^2$` is inline. `$ x^2 $` with spaces (or newlines) inside both dollars is a display equation on its own line.
- One letter is a variable; several letters form a name. `$ab$` fails with `unknown variable: ab`; write `$a b$`. Quoted text is upright text: `$x "if" y > 0$`, `$x_"max"$`.
- Group with parentheses, not braces: `x^(2n)`, `e^(-x^2)`, `sum_(i=1)^n`. The grouping parentheses are not printed; braces are.
- Fractions: `a/b`, `(a + b)/(c + d)`, `frac(a, b)`. Roots: `sqrt(x)`, `root(3, x)`.
- Line breaks with `\`, alignment with `&`: `$ a &= b + c \ &= d $`.
- `mat(1, 2; 3, 4)` (rows separated by `;`), `vec(x, y)` (a column vector, not an arrow), `cases(1 & "if" x > 0, 0 & "else")`, `binom(n, k)`.
- `arrow(v)` is LaTeX's `\vec{v}`. Accents: `hat(x)`, `macron(x)` (bar), `tilde(x)`, `dot(x)`, `overline(x)`.
- Styles: `bold(x)`, `upright(x)`, `italic(x)`, `cal(L)`, `bb(R)`, `frak(g)`, and `RR`, `NN`, `ZZ`, `QQ`, `CC` directly.
- Built-in operators: `sin`, `cos`, `log`, `ln`, `exp`, `lim`, `max`, `min`, `det`, `sup`, `inf`. Define others with `op("argmax", limits: #true)`.
- Symbols by name: `alpha`, `Omega`, `infinity` (or `oo`), `partial`, `nabla`, `dif` (upright d), `in`, `subset.eq`, `union`, `inter`, `forall`, `exists`, `plus.minus`, `times`, `dot`, `approx`, `equiv`, `ell`. Shorthands: `->`, `=>`, `<=>`, `<=`, `>=`, `!=`, `|->`, `...`. Variants use dots: `arrow.r.long`, `arrow.l.r.double`, `dots.c`, `chevron.l` and `chevron.r` for angle brackets.
- Use code in math with `#`: `$x = #value$`, `$#calc.round(3.14159, digits: 2)$`.
- Number display equations with `#set math.equation(numbering: "(1)")`, label them (`$ ... $ <eq:main>`), and reference them with `@eq:main`.

## LaTeX to Typst

| LaTeX | Typst |
|---|---|
| `\documentclass[11pt,a4paper]{article}` | `#set page(paper: "a4")` and `#set text(size: 11pt)` |
| `\usepackage{geometry}` margins | `#set page(margin: 2.5cm)` |
| `\title`, `\maketitle` | write the title block yourself, or a template function |
| `\section{X}`, `\subsection{X}` | `= X`, `== X`, numbered with `#set heading(numbering: "1.1")` |
| `\section*{X}` | `#heading(numbering: none)[X]` |
| `\textbf{x}`, `\emph{x}`, `\texttt{x}` | `*x*`, `_x_`, `` `x` `` |
| `\textcolor{red}{x}`, `{\small x}` | `#text(fill: red)[x]`, `#text(size: 9pt)[x]` |
| `itemize`, `enumerate`, `description` | `- x`, `+ x`, `/ Term: x` |
| `\label{x}`, `\ref{x}`, `\eqref{x}` | `<x>`, `@x` |
| `\cite{k}`, `\citet{k}` | `@k`, `#cite(<k>, form: "prose")` |
| `\footnote{x}` | `#footnote[x]` |
| `\href{url}{text}`, `\url{url}` | `#link("url")[text]`, `#link("url")` |
| `\includegraphics[width=.5\textwidth]{f}` | `#image("f.png", width: 50%)` |
| `figure` with `\caption` | `#figure(image(...), caption: [...]) <fig:x>` |
| `tabular`, `\hline`, `\multicolumn` | `#table(...)`, `table.hline()`, `table.cell(colspan: n)[...]` |
| `\tableofcontents` | `#outline()` |
| `\newpage`, `\clearpage` | `#pagebreak()` |
| `\vspace{1cm}`, `\hspace{1cm}`, `\hfill` | `#v(1cm)`, `#h(1cm)`, `#h(1fr)` |
| `\centering`, `center` environment | `#align(center)[...]` |
| `\\`, `\noindent` | `\` (backslash then space or newline); no indent by default |
| `\newcommand{\x}[1]{...}` | `#let x(arg) = [...]` |
| `\input{f}` | `#include "f.typ"` |
| `\twocolumn`, `multicols` | `#set page(columns: 2)`, `#columns(2)[...]` |
| `\bibliography{refs}`, `\bibliographystyle{ieee}` | `#bibliography("refs.bib", style: "ieee")` |
| ` ``quotes'' ` | `"quotes"` (smart quotes are automatic) |
| `\%`, `\&`, `\$`, `\#` | `%`, `&`, `\$`, `\#` |
| `$$ x $$`, `equation`, `align` | `$ x $`, numbered via `math.equation(numbering: ...)`, `&` and `\` |
| `\frac{a}{b}`, `\sqrt[n]{x}`, `x^{ab}` | `a/b` or `frac(a, b)`, `root(n, x)`, `x^(a b)` |
| `\alpha`, `\infty`, `\to`, `\Rightarrow`, `\leq`, `\neq`, `\cdot`, `\pm` | `alpha`, `infinity`, `->`, `=>`, `<=`, `!=`, `dot`, `plus.minus` |
| `\mathbb{R}`, `\mathbf{x}`, `\mathrm{d}`, `\mathcal{L}`, `\text{if}` | `RR`, `bold(x)`, `upright(d)`, `cal(L)`, `"if"` |
| `\sum_{i=1}^{n}`, `\int_0^1`, `\lim_{x \to 0}` | `sum_(i=1)^n`, `integral_0^1`, `lim_(x -> 0)` |
| `\vec{v}`, `\hat{x}`, `\bar{x}` | `arrow(v)`, `hat(x)`, `macron(x)` |
| `\left( ... \right)`, `\langle x \rangle`, `\|x\|` | automatic, or `lr(...)`; `chevron.l x chevron.r`; `norm(x)` |
| `pmatrix`, `bmatrix`, `cases` | `mat(...)`, `mat(delim: "[", ...)`, `cases(...)` |
| `\operatorname{rank}`, `\quad` | `op("rank")`, `quad` |

Markdown converts almost directly: `#` headings become `=`, `**bold**` becomes `*bold*`, `*italic*` becomes `_italic_`, `[text](url)` becomes `#link("url")[text]`, `![alt](img.png)` becomes `#image("img.png", alt: "alt")`, and pipe tables become `#table`. Lists, inline code, and fenced code blocks stay the same. Escape `#`, `$`, `@`, and `<` in the text.

## Common mistakes

| Symptom | Cause and fix |
|---|---|
| Function name printed as text, e.g. "pagebreak()" | Missing `#` in markup: `#pagebreak()`. |
| `unknown variable: ab` in math | Multi-letter run in math. Write `a b` for a product, `"ab"` for text, or the correct name (`alpha`, `inter`). |
| `unknown variable` or `unknown symbol modifier` for a LaTeX symbol | Typst names differ: `\pm` is `plus.minus`, `\cap` is `inter`, `\hbar` is `planck`, `\langle` is `chevron.l`. |
| `unclosed delimiter` from a price like `$100` | `$` starts math. Write `\$100` in markup. A `$` inside a string literal is fine. |
| `label <example.com> does not exist` from an email address | `@` starts a reference. Write `jane\@example.com`, or `#link("mailto:jane@example.com")`. |
| `cannot reference heading without numbering` | Add `#set heading(numbering: "1.")`, or link without a number: `#link(<intro>)[the introduction]`. Same for equations. |
| `can only be used when context is known` | Wrap in `context`: `#context counter(page).get()`, `#context query(heading)`, `#context here().page()`. |
| `expected relative length or fraction, found integer` | Lengths need units: `v(10pt)`, not `v(10)`. |
| `cannot add string and integer`, `cannot add content and integer` | Convert first: `"Total: " + str(n)`, or write `[Total: #n]`. |
| `expected string, found content` | Pass a string where a string is required: `text(font: "Libertinus Serif")`, not `[Libertinus Serif]`. |
| `element text has no method len` and similar | Content is not a string. Keep data as strings in code and convert to content only for display. |
| `cannot loop over integer`, or a dictionary where an array was expected | `(1)` is just `1`; a one-element array is `(1,)`. An empty dictionary is `(:)`. |
| A set rule has no effect after an `if` or `for` | `set` applies only inside its block. Use a conditional set rule at top level: `#set text(red) if draft`. |
| `page configuration is not allowed inside of containers` | Move `set page` to top level, or into a template applied with `#show: ...`. |
| `expected label, found string` from `cite` | `#cite(<key>)`, not `#cite("key")`. |
| `unknown font family` warning | The font is not installed; text falls back to another font. Use a bundled font or add the font file to `fonts/`. |
| `no whitespace between language tag and raw text` warning | Put a space or newline after the raw block's language tag and use identifier tags (`cpp`, not `c++`). |
| `file not found` | Paths are relative to the `.typ` file; `/` starts at the project root. Check the file exists. |
| "Figure Figure 1" or "Section Section 2" | A reference prints its own supplement. Write `@fig:x`, not `Figure @fig:x`. |
| Text runs into a neighbor or off the page | Long words in narrow columns, or fixed widths. Use `fr` or `%` widths, `auto` columns, and check with `typst.preview`. |
| A blank page | A `pagebreak()` at the end of the document, or two in a row. Use `pagebreak(weak: true)`, which never creates an empty page. |

Removed or renamed APIs that older examples still use:

| Old | Typst 0.15 |
|---|---|
| `locate(loc => ...)`, `style(styles => ...)` | `context ...` |
| `query(selector, loc)`, `measure(body, styles)` | `query(selector)`, `measure(body)` inside `context` |
| `json.decode(s)`, `csv.decode(s)`, `image.decode(s)` | `json(bytes(s))`, `csv(bytes(s))`, `image(bytes(s))` |
| `pattern(...)` | `tiling(...)` |
| `path(...)` for shapes | `curve(...)`; `path` is now the file path type |
| `angle.l`, `angle.r` | `chevron.l`, `chevron.r` |
| `sect` | `inter` |
| `#cite("key")` | `#cite(<key>)` |
| Backslashes in file paths | Forward slashes only |
