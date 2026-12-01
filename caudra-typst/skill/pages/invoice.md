# Invoice template

An invoice whose line totals, subtotal, tax, and total are computed in Typst code from a list of items, so the numbers can never disagree with each other.

Start from it, then edit the `data` block at the top of the new file:

```js
await typst.new("invoices/INV-2026-0142.typ", { template: "invoice" });
```

The `data` block holds:

- `seller`: the name, address lines, email, and tax ID.
- `client`: the name and address lines.
- `number`, `issued` (a `datetime`), and `due-days`. The due date is computed from them.
- `currency` and `tax-rate` (`0.085` is 8.5 %).
- `items`: an array of `(description, quantity, price)` dictionaries. Every amount updates when it changes.
- `payment`: the payment details, as content.

How it is built:

- `money` formats an amount with two decimals and thousands separators. Typst has no number-format function, so the helper works in whole cents to avoid float rounding.
- Amounts are strings built in code, so the dollar sign needs no escape. In markup, write `\$`, because a bare `$` starts math.
- `table(..rows)` spreads a computed array into table cells.

Adapting it:

- To read the items from a file, write `items: csv("items.csv", row-type: dictionary)` and convert each `quantity` and `price` with `float(...)` before computing: CSV values are strings. `json("items.json")` keeps numbers as numbers.
- For a currency that goes after the amount, change the last line of `money`.
- A long item list breaks across pages, and the header row repeats. The totals table and the payment block stay together at the end.
