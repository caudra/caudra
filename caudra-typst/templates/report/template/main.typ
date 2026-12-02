// Edit the values in `data`, then write the report after the layout. The layout makes the title
// page, the table of contents, the header and the page numbers from these values.
#let data = (
  title: [Quarterly Infrastructure Review],
  subtitle: [Reliability, capacity, and cost for Q3 2026],
  author: "Platform Engineering",
  date: datetime(year: 2026, month: 10, day: 5),
  paper: "a4",
  accent: rgb("#1f4e79"),
)

// Layout
#let report(data, body) = {
  let accent = data.accent
  set document(title: data.title, author: data.author, date: data.date)
  set page(paper: data.paper, margin: (x: 2.5cm, y: 2.5cm))
  set text(font: "Libertinus Serif", size: 11pt, lang: "en")
  set par(justify: true, leading: 0.65em, spacing: 1.2em)
  set heading(numbering: "1.1")
  set math.equation(numbering: "(1)")
  show heading: set text(fill: accent)
  show heading: set block(above: 1.5em, below: 0.9em)
  show heading.where(level: 1): set text(size: 16pt)
  show link: set text(fill: accent)
  show figure.where(kind: table): set figure.caption(position: top)
  show figure.caption: set text(size: 10pt)

  align(center + horizon)[
    #text(size: 12pt, fill: luma(90), upper(data.author))
    #v(1.5em)
    #text(size: 28pt, weight: "bold", fill: accent, data.title)
    #v(0.6em)
    #text(size: 15pt, data.subtitle)
    #v(3em)
    #line(length: 40%, stroke: 0.8pt + accent)
    #v(1em)
    #data.date.display("[month repr:long] [day padding:none], [year]")
  ]

  set page(
    numbering: "1",
    header: {
      set text(size: 9pt, fill: luma(110))
      data.title
      h(1fr)
      data.date.display("[month repr:short] [year]")
      v(-0.6em)
      line(length: 100%, stroke: 0.4pt + luma(170))
    },
  )
  counter(page).update(1)
  outline(depth: 2)
  pagebreak()
  body
}

#show: report.with(data)

= Summary

The platform met its availability target in every month of the quarter.
Peak load grew by a third (@fig:load), while total spend stayed within budget
(@tab:cost). @sec:capacity proposes the capacity plan for Q4.

= Reliability

== Availability

Availability is the share of minutes in which the public API answered
within its latency objective.#footnote[Measured from three external probes;
a minute counts as down when two of them fail.] For a month with $n$ minutes
of which $d$ were down, availability is

$ A = (n - d) / n times 100 % $ <eq:availability>

@eq:availability gives 99.97 % for September, above the 99.95 %
objective. The two incidents of the quarter are described in the
post-mortem archive, following the practice of #link("https://sre.google/")[Google SRE] @beyer2016.

== Load

#figure(
  {
    let months = (("July", 62), ("August", 71), ("September", 84))
    grid(
      columns: (2.4cm, 1fr, 1.4cm),
      row-gutter: 0.7em,
      column-gutter: 0.8em,
      align: (right + horizon, left + horizon, left + horizon),
      ..months
        .map(((month, load)) => (
          month,
          box(width: load * 1%, height: 0.9em, fill: data.accent.lighten(20%)),
          [#load k],
        ))
        .flatten(),
    )
  },
  caption: [Peak requests per second, in thousands.],
) <fig:load>

= Capacity plan <sec:capacity>

The load trend in @fig:load reaches the current ceiling of 110 k requests per
second in the first quarter of 2027 @kleppmann2017. We therefore propose:

+ Add two nodes to each regional cluster in November.
+ Move batch jobs to the off-peak window.
+ Review the ceiling again after the January sales event.

= Cost

#figure(
  table(
    columns: (1fr, auto, auto, auto),
    align: (left, right, right, right),
    stroke: none,
    table.hline(stroke: 0.8pt),
    table.header([*Service*], [*Budget (k)*], [*Actual (k)*], [*Delta*]),
    table.hline(stroke: 0.4pt),
    [Compute], [410], [396], [−14],
    [Storage], [120], [127], [+7],
    [Network], [85], [81], [−4],
    table.hline(stroke: 0.4pt),
    [*Total*], [*615*], [*604*], [*−11*],
    table.hline(stroke: 0.8pt),
  ),
  caption: [Quarterly spend by service, in thousands of dollars.],
) <tab:cost>

// The entries live in the document so the report compiles on its own. In a real project, keep
// them in `refs.bib` and write `#bibliography("refs.bib", title: [References], style: "ieee")`.
#bibliography(
  bytes(
    "@book{beyer2016,
      title = {Site Reliability Engineering},
      author = {Beyer, Betsy and Jones, Chris and Petoff, Jennifer and Murphy, Niall Richard},
      publisher = {O'Reilly Media},
      year = {2016},
    }
    @book{kleppmann2017,
      title = {Designing Data-Intensive Applications},
      author = {Kleppmann, Martin},
      publisher = {O'Reilly Media},
      year = {2017},
    }",
  ),
  title: [References],
  style: "ieee",
)
