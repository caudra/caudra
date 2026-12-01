# Letter template

A one-page business letter: sender block, recipient address, date, subject line, body, and signature, with the sender's details repeated in the footer.

How it is built:

- The sender and recipient are plain variables at the top, so the letter can be reused by editing only those lines.
- `grid` places the recipient address and the sender block side by side.
- `par(first-line-indent: 0pt)` and paragraph spacing give the block style common in business letters.
- `v(...)` leaves room for a handwritten signature.

```typ
#let sender = (
  name: "Clara Hoffmann",
  company: "Hoffmann Acoustics GmbH",
  street: "Lindenstraße 12",
  city: "10969 Berlin",
  phone: "+49 30 1234 5678",
  email: "clara@hoffmann-acoustics.example",
)
#let recipient = [
  Mr. Daniel Okafor \
  Facilities Manager \
  Riverside Concert Hall \
  45 Quay Street \
  Manchester M3 3JE \
  United Kingdom
]
#let date = datetime(year: 2026, month: 11, day: 30)
#let accent = rgb("#2b4c7e")

#set document(title: "Proposal for the acoustic survey", author: sender.name)
#set page(
  paper: "a4",
  margin: (top: 2.5cm, bottom: 3cm, x: 2.5cm),
  footer: {
    set text(size: 8pt, fill: luma(100))
    line(length: 100%, stroke: 0.4pt + luma(180))
    v(-0.4em)
    grid(
      columns: (1fr, 1fr, 1fr),
      align: (left, center, right),
      sender.company, [#sender.street, #sender.city], sender.phone,
    )
  },
)
#set text(font: "Libertinus Serif", size: 11pt, lang: "en")
#set par(justify: true, spacing: 1.1em)

#grid(
  columns: (1fr, auto),
  align: (left + bottom, right + top),
  [
    #text(size: 8pt, fill: luma(100))[#sender.company · #sender.street · #sender.city]
    #v(0.2em)
    #recipient
  ],
  [
    #text(size: 16pt, weight: "bold", fill: accent, sender.company)
    #v(0.3em)
    #set text(size: 9.5pt)
    #sender.name \
    #sender.street \
    #sender.city \
    #sender.phone \
    #link("mailto:" + sender.email, sender.email)
  ],
)

#v(1.5cm)
#align(right, date.display("[day padding:none] [month repr:long] [year]"))
#v(0.5cm)

*Proposal for the acoustic survey of the main auditorium*

Dear Mr. Okafor,

thank you for your visit to our office last week and for the detailed floor
plans of the main auditorium. As discussed, we propose to measure the
reverberation time and the speech clarity at twenty seats across the stalls
and both balconies, with the hall empty and again during a rehearsal.

The survey takes two days on site. We will deliver a written report with the
measured values, a comparison against the targets for symphonic music and
spoken word, and a ranked list of treatments with their expected effect and
cost. The fixed price for the survey and the report is EUR 8,400 plus VAT.

If the proposal suits you, we could start in the second week of January. I
would be glad to answer any questions by phone or email.

Kind regards,

#v(1.2cm)
#sender.name \
#text(fill: luma(90))[Managing Director, #sender.company]
```
