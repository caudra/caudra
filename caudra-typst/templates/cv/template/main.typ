// Edit the values in `data`. The layout below reads them. Keep the CV to one page and check it
// with `typst.preview`.
#let data = (
  name: "Maya Lindqvist",
  headline: "Senior Backend Engineer",
  contact: (
    "Stockholm, Sweden",
    "+46 70 123 45 67",
    link("mailto:maya@lindqvist.example")[maya\@lindqvist.example],
    link("https://github.com/maya-example")[github.com/maya-example],
  ),
  profile: [
    Backend engineer with nine years of experience building payment and logistics
    systems in Rust and Go. I design services that stay simple under load, lead
    small teams through migrations, and care about observability and on-call health.
  ],
  experience: (
    (
      role: [Senior Backend Engineer],
      place: [Klarvik Payments, Stockholm],
      dates: [2022 -- present],
      points: (
        [Led the move of the settlement pipeline from batch jobs to an event-driven design, cutting payout latency from 24 hours to 15 minutes.],
        [Designed the idempotency layer used by all payment APIs, which ended duplicate charges during network retries.],
        [Mentored four engineers; two now lead their own teams.],
      ),
    ),
    (
      role: [Backend Engineer],
      place: [Nordfrakt Logistics, Gothenburg],
      dates: [2018 -- 2022],
      points: (
        [Built the route-planning service in Go, handling 40,000 shipments a day.],
        [Introduced tracing and service-level objectives across twelve services.],
      ),
    ),
    (
      role: [Software Developer],
      place: [Sundqvist Consulting, Uppsala],
      dates: [2016 -- 2018],
      points: ([Delivered booking and inventory systems for retail and healthcare clients.],),
    ),
  ),
  education: (
    (
      role: [M.Sc. Computer Science],
      place: [KTH Royal Institute of Technology],
      dates: [2014 -- 2016],
      points: ([Thesis: _Consistency trade-offs in geo-replicated databases._],),
    ),
  ),
  skills: (
    ([Languages], [Rust, Go, SQL, Python, TypeScript]),
    ([Systems], [PostgreSQL, Kafka, Redis, Kubernetes, Terraform]),
    ([Practices], [Distributed systems design, incident response, code review]),
    ([Spoken], [Swedish (native), English (fluent), German (good)]),
  ),
  accent: rgb("#7a2e2e"),
)

// Layout
#let accent = data.accent

#set document(title: data.name + " - CV", author: data.name)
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

#let entry(item) = block(breakable: false, below: 1em)[
  #grid(
    columns: (1fr, auto),
    row-gutter: 0.45em,
    strong(item.role), text(fill: luma(90), item.dates),
    emph(item.place), [],
  )
  #v(0.2em)
  #if item.points.len() == 1 { item.points.first() } else { list(..item.points) }
]

#align(center)[
  #text(size: 24pt, weight: "bold", tracking: 0.5pt, data.name) \
  #v(0.2em)
  #text(size: 12pt, fill: accent, data.headline) \
  #v(0.2em)
  #text(size: 9.5pt, data.contact.join([ #h(0.4em) | #h(0.4em) ]))
]

= Profile

#data.profile

= Experience

#for item in data.experience { entry(item) }

= Education

#for item in data.education { entry(item) }

= Skills

#grid(
  columns: (auto, 1fr),
  column-gutter: 1em,
  row-gutter: 0.6em,
  ..data.skills.map(((area, named)) => (strong(area), named)).flatten(),
)
