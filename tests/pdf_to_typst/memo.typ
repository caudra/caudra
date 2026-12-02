#set document(title: [Board memo], author: "Northwind Cooperative")
#set page(
  paper: "us-letter",
  margin: (x: 1in, top: 1.1in, bottom: 1in),
  header: align(right, text(size: 9pt, fill: luma(90))[Northwind Cooperative · Board memo]),
  footer: context align(center, text(size: 9pt, counter(page).display("1"))),
)
#set text(font: "Libertinus Serif", size: 11pt, lang: "en")
#set par(justify: true, spacing: 1em)
#show heading: set text(size: 13pt)
#show heading: set block(above: 1.4em, below: 0.8em)

#grid(
  columns: (auto, 1fr),
  column-gutter: 1em,
  row-gutter: 0.5em,
  [*To:*], [Board of directors],
  [*From:*], [Mira Okafor, treasurer],
  [*Date:*], [March 4, 2026],
  [*Subject:*], [Budget for the new cold store],
)
#line(length: 100%, stroke: 0.6pt)

= Summary

The cooperative outgrew its cold store last autumn. On eleven days in October, members had to
leave produce on the loading dock because the store was full. This memo asks the board to
approve a budget of \$148,500 for a second store beside the packing shed, to be built before
the next harvest.

= Options we compared

We asked three suppliers for quotes and visited two cooperatives that built stores of the same
size. The options below include the building, the cooling plant and three years of service.

#table(
  columns: (2fr, 1fr, 1fr, 1.4fr),
  align: (left, right, right, left),
  stroke: none,
  table.hline(stroke: 0.8pt),
  table.header([*Option*], [*Cost*], [*Capacity*], [*Ready by*]),
  table.hline(stroke: 0.4pt),
  [Panel store, ammonia plant], [\$148,500], [120 t], [July 2026],
  [Panel store, CO#sub[2] plant], [\$163,200], [120 t], [August 2026],
  [Rented containers], [\$61,000], [60 t], [April 2026],
  table.hline(stroke: 0.8pt),
)

The rented containers cost least in the first year, but rent over five years would exceed the
cost of the panel store, and they hold only half as much.

= Recommendation

- Approve the panel store with the ammonia plant, at \$148,500.
- Fund it from the reserve (\$90,000) and a five-year loan for the rest.
- Ask the operations committee to report on progress every month until the store is in use.

The board meets on March 18. Please send questions to the treasurer before then.
