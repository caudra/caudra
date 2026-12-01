# Report template

A multi-page report: a title page without a page number, a table of contents, numbered headings, a figure drawn in Typst, a booktabs-style table, a numbered equation, footnotes, cross-references, and a bibliography.

Start from it, then edit the `data` block at the top of the new file and write the report below `#show: report.with(data)`:

```js
await typst.new("reports/q3.typ", { template: "report" });
```

The `data` block holds `title`, `subtitle`, `author`, `date` (a `datetime`), `paper`, and `accent`. The `report` function makes the title page, the table of contents, the header and the page numbers from them, so the body below it is plain markup.

How it is built:

- `set document(...)` fills the PDF metadata. PDF/UA export needs the title.
- The title page comes first. The `set page(numbering: ...)` that follows it starts a new page, and `counter(page).update(1)` makes that page number 1.
- `show heading.where(level: 1): set text(...)` styles only top-level headings.
- `show: report.with(data)` passes everything after it to `report` as `body`.

Adapting it:

- To start each chapter on a new page, add `show heading.where(level: 1): it => { pagebreak(weak: true); it }` inside `report`. A weak page break never leaves an empty page.
- The bibliography is loaded from `bytes(...)` so the template needs no other file. In a real project, write `refs.bib` and call `bibliography("refs.bib")`.
- To use a real image, replace the drawn chart with `image("chart.png", width: 80%)`.
- Split a long report into chapters with `#include "chapters/results.typ"`.
