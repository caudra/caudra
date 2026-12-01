# Slides template

A 16:9 slide deck without any package. Each slide is one page.

How it is built:

- `set page(paper: "presentation-16-9")` gives a 16:9 page. Slides need large text, so the base size is 24pt.
- `slide(title, body)` starts with `pagebreak(weak: true)`: a weak break never creates an empty page, so the first slide does not leave a blank page before it.
- The footer shows the slide number with `context counter(page).display()`. Reading a counter needs `context`.
- Keep every slide to one page. Long content overflows onto an extra page silently, so check with `typst.preview`.
- `grid` makes two-column slides. A `block` with `fill` and `inset` makes a highlighted box.

```typ
#let title = [Moving the Settlement Pipeline to Events]
#let speaker = [Maya Lindqvist · Platform Team]
#let accent = rgb("#24487a")

#set document(title: title)
#set page(
  paper: "presentation-16-9",
  margin: (x: 1.6cm, top: 1.2cm, bottom: 1.4cm),
  footer: context {
    set text(size: 13pt, fill: luma(130))
    speaker
    h(1fr)
    counter(page).display()
  },
)
#set text(font: "New Computer Modern", size: 24pt, lang: "en")
#set list(spacing: 0.8em, marker: text(fill: accent)[▸])
#set enum(spacing: 0.8em)

#let slide(heading, body) = {
  pagebreak(weak: true)
  block(width: 100%, below: 0.9em)[
    #text(size: 34pt, weight: "bold", fill: accent, heading)
    #v(-0.5em)
    #line(length: 100%, stroke: 1.5pt + accent)
  ]
  body
}

#let title-slide(title, subtitle) = {
  pagebreak(weak: true)
  set page(footer: none, fill: accent)
  set text(fill: white)
  align(left + horizon)[
    #text(size: 44pt, weight: "bold", title)
    #v(0.4em)
    #text(size: 24pt, subtitle)
  ]
}

#title-slide(title, speaker)

#slide[Why change][
  - Payouts wait up to *24 hours* for the nightly batch.
  - One failed job delays every merchant.
  - Reruns are manual and take an engineer half a day.
]

#slide[The new design][
  #grid(
    columns: (1fr, 1fr),
    column-gutter: 1.2cm,
    [
      + Each payment emits an event.
      + Settlement consumes events per merchant.
      + Payouts leave within minutes.
    ],
    block(width: 100%, inset: 14pt, radius: 6pt, fill: accent.lighten(88%))[
      *Result* \
      Payout latency fell from 24 hours to *15 minutes*.
    ],
  )
]

#slide[Correctness][
  Every payout must equal the sum of its payments:
  $ "payout"_m = sum_(p in P_m) "amount"_p - "fees"_m $
  The reconciler checks this for every merchant each hour.
]

#slide[Next steps][
  - Move refunds onto the same event stream.
  - Retire the batch job after one quiet month.
]
```
