# Invoice template

An invoice whose line totals, subtotal, tax, and total are computed in Typst code from an array of items, so the numbers can never disagree with each other.

How it is built:

- `items` is an array of dictionaries. Change it, or load it with `json("items.json")` or `csv("items.csv", row-type: dictionary)`, and every amount updates.
- `money` formats an amount with two decimals and thousands separators. Typst has no number-format function, so the helper works in whole cents to avoid float rounding.
- Amounts are strings built in code, so the dollar sign needs no escape. In markup, write `\$`, because a bare `$` starts math.
- `table(..rows)` spreads a computed array into table cells.

```typ
#let seller = (
  name: "Northwind Studio LLC",
  address: ("118 Harbor Street", "Portland, OR 97209", "United States"),
  email: "billing@northwind.example",
  tax-id: "EIN 12-3456789",
)
#let client = ("Bluefin Analytics Inc.", "Attn: Accounts Payable", "500 Market Street, Suite 300", "San Francisco, CA 94105")
#let invoice = (number: "INV-2026-0142", issued: datetime(year: 2026, month: 11, day: 30), due-days: 30)
#let tax-rate = 0.085
#let items = (
  (description: "Discovery workshop (2 days)", quantity: 2, price: 1800),
  (description: "Dashboard design, hourly", quantity: 36.5, price: 145),
  (description: "Front-end implementation, hourly", quantity: 52, price: 135),
  (description: "Hosting setup and handover", quantity: 1, price: 950),
)
#let accent = rgb("#0f5257")

#let money(amount) = {
  let cents = int(calc.round(amount * 100))
  let whole = str(calc.quo(cents, 100))
  let digits = whole.clusters().rev().chunks(3).map(group => group.rev().join()).rev().join(",")
  let rest = str(calc.rem(cents, 100))
  "$" + digits + "." + if rest.len() < 2 { "0" + rest } else { rest }
}
#let line-total(item) = item.quantity * item.price
#let subtotal = items.map(line-total).sum()
#let tax = subtotal * tax-rate
#let total = subtotal + tax
#let due = invoice.issued + duration(days: invoice.due-days)
#let day(d) = d.display("[month repr:long] [day padding:none], [year]")

#set document(title: "Invoice " + invoice.number, author: seller.name)
#set page(paper: "us-letter", margin: (x: 2cm, top: 2cm, bottom: 2.5cm))
#set text(font: "Libertinus Serif", size: 10.5pt, lang: "en")

#grid(
  columns: (1fr, auto),
  align: (left + top, right + top),
  [
    #text(size: 18pt, weight: "bold", fill: accent, seller.name) \
    #seller.address.join(linebreak()) \
    #seller.email
  ],
  [
    #text(size: 26pt, weight: "bold", tracking: 2pt, fill: accent)[INVOICE]
    #v(0.2em)
    #table(
      columns: 2,
      stroke: none,
      inset: (x: 0pt, y: 3pt),
      column-gutter: 1em,
      align: (left, right),
      [Invoice no.], strong(invoice.number),
      [Issued], day(invoice.issued),
      [Due], day(due),
    )
  ],
)

#v(1cm)
#text(size: 9pt, weight: "bold", fill: accent, tracking: 1pt)[BILL TO]
#v(-0.4em)
#client.join(linebreak())
#v(0.8cm)

#table(
  columns: (1fr, auto, auto, auto),
  align: (left, right, right, right),
  inset: (x: 8pt, y: 7pt),
  stroke: (x, y) => if y > 0 { (bottom: 0.4pt + luma(200)) },
  fill: (x, y) => if y == 0 { accent },
  table.header(
    ..([Description], [Quantity], [Unit price], [Amount]).map(text.with(fill: white, weight: "bold")),
  ),
  ..items
    .map(item => (
      item.description,
      str(item.quantity),
      money(item.price),
      money(line-total(item)),
    ))
    .flatten(),
)

#align(right, table(
  columns: (auto, 3cm),
  align: right,
  stroke: none,
  inset: (x: 8pt, y: 5pt),
  [Subtotal], money(subtotal),
  [Tax (#calc.round(tax-rate * 100, digits: 1)%)], money(tax),
  table.hline(stroke: 0.8pt + accent),
  text(weight: "bold")[Total due], text(weight: "bold", money(total)),
))

#v(1fr)
#block(width: 100%, inset: 12pt, radius: 4pt, fill: accent.lighten(90%))[
  *Payment details* \
  Bank transfer to Pacific Coast Bank, routing number 123000848,
  account 004417726. Please quote #invoice.number with your payment.
  Payment is due within #invoice.due-days days. #seller.tax-id.
]
```
