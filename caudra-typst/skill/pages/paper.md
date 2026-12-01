# Paper template

A two-column academic paper: a title block and abstract across both columns, numbered sections, numbered equations with references, a figure, a table, and a bibliography.

Start from it, then edit the `data` block at the top of the new file and write the paper below `#show: paper.with(data)`:

```js
await typst.new("paper/main.typ", { template: "paper" });
```

The `data` block holds `title`, `authors` (each with `name`, `affiliation` and `email`), `abstract`, and `paper`. The `paper` function sets the title block and the abstract across both columns from them.

How it is built:

- `set page(columns: 2)` lays out the body in two columns.
- `place(top + center, float: true, scope: "parent", clearance: ...)` puts the title block above both columns. `scope: "parent"` is what makes it span the page instead of one column.
- `set math.equation(numbering: "(1)")` numbers display equations so `@eq:loss` can refer to them. A reference to an unnumbered equation is an error.
- `figure(..., placement: top)` floats a figure to the top of its column.

Adapting it:

- `figure(..., scope: "parent", placement: top)` spans both columns; use it for wide tables.
- The bibliography is loaded from `bytes(...)` so the template needs no other file. In a real project, write `refs.bib` and call `bibliography("refs.bib")`.
- Many authors overflow one row: give the author grid fewer columns, such as `columns: (1fr,) * 3`.
