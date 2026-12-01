# CV template

A one-page CV: name and contact line, section headings styled by a show rule, and entries with the role on the left and dates on the right.

How it is built:

- `show heading.where(level: 1): it => ...` turns every `= Section` into small caps with a rule underneath. The document body stays plain markup.
- `entry(...)` is a function that lays out one position with `grid`, so every entry lines up the same way.
- `#set list(...)` tightens bullet spacing for the whole document.
- `set page(margin: ...)` is narrower than the default because a CV should fit on one page. Check with `typst.preview` that it does.

```typ
#let name = "Maya Lindqvist"
#let headline = "Senior Backend Engineer"
#let contact = (
  "Stockholm, Sweden",
  "+46 70 123 45 67",
  link("mailto:maya@lindqvist.example")[maya\@lindqvist.example],
  link("https://github.com/maya-example")[github.com/maya-example],
)
#let accent = rgb("#7a2e2e")

#set document(title: name + " - CV", author: name)
#set page(paper: "a4", margin: (x: 1.8cm, y: 1.6cm))
#set text(font: "Libertinus Serif", size: 10.5pt, lang: "en")
#set par(justify: true, leading: 0.55em, spacing: 0.8em)
#set list(indent: 0.4em, spacing: 0.5em, marker: text(fill: accent)[•])

#show heading.where(level: 1): it => block(above: 1.3em, below: 0.7em, width: 100%)[
  #set text(size: 12pt, weight: "bold", fill: accent)
  #smallcaps(it.body)
  #v(-0.65em)
  #line(length: 100%, stroke: 0.6pt + accent)
]

#let entry(role, place, dates, body) = block(breakable: false, below: 1em)[
  #grid(
    columns: (1fr, auto),
    row-gutter: 0.45em,
    [*#role*], text(fill: luma(90), dates),
    emph(place), [],
  )
  #v(0.2em)
  #body
]

#align(center)[
  #text(size: 24pt, weight: "bold", tracking: 0.5pt, name) \
  #v(0.2em)
  #text(size: 12pt, fill: accent, headline) \
  #v(0.2em)
  #text(size: 9.5pt, contact.join([ #h(0.4em) | #h(0.4em) ]))
]

= Profile

Backend engineer with nine years of experience building payment and logistics
systems in Rust and Go. I design services that stay simple under load, lead
small teams through migrations, and care about observability and on-call health.

= Experience

#entry([Senior Backend Engineer], [Klarvik Payments, Stockholm], [2022 -- present])[
  - Led the move of the settlement pipeline from batch jobs to an event-driven
    design, cutting payout latency from 24 hours to 15 minutes.
  - Designed the idempotency layer used by all payment APIs, which ended
    duplicate charges during network retries.
  - Mentored four engineers; two now lead their own teams.
]

#entry([Backend Engineer], [Nordfrakt Logistics, Gothenburg], [2018 -- 2022])[
  - Built the route-planning service in Go, handling 40,000 shipments a day.
  - Introduced tracing and service-level objectives across twelve services.
]

#entry([Software Developer], [Sundqvist Consulting, Uppsala], [2016 -- 2018])[
  - Delivered booking and inventory systems for retail and healthcare clients.
]

= Education

#entry([M.Sc. Computer Science], [KTH Royal Institute of Technology], [2014 -- 2016])[
  Thesis: _Consistency trade-offs in geo-replicated databases._
]

= Skills

#grid(
  columns: (auto, 1fr),
  column-gutter: 1em,
  row-gutter: 0.6em,
  [*Languages*], [Rust, Go, SQL, Python, TypeScript],
  [*Systems*], [PostgreSQL, Kafka, Redis, Kubernetes, Terraform],
  [*Practices*], [Distributed systems design, incident response, code review],
  [*Spoken*], [Swedish (native), English (fluent), German (good)],
)
```
