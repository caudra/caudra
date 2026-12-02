# Letter template

A one-page business letter: sender block, recipient address, date, subject line, body, and signature, with the sender's details repeated in the footer.

Start from it, then edit the `data` block at the top of the new file:

```js
await typst.new("letters/okafor.typ", { template: "letter" });
```

The `data` block holds:

- `sender`: name, title, company, street, city, phone and email. The letterhead, the return address line, the footer and the signature all read it.
- `recipient`: the address lines, as an array of strings.
- `date`, `subject`, `greeting`, `body` and `closing`. `body` is content in `[...]`, so it is plain markup: a blank line starts a new paragraph.
- `accent`: the letterhead's color.

How it is built:

- `grid` places the recipient address and the sender block side by side.
- `par(spacing: ...)` with no first-line indent gives the block style common in business letters.
- `v(...)` leaves room for a handwritten signature.

Adapting it:

- For a US letter, set `paper: "us-letter"` in `set page` and write the date as `[month repr:long] [day padding:none], [year]`.
- A long body runs onto a second page, and the footer repeats there. Check with `typst.preview`.
- An email address in `body` must be written `name\@example.com`, because `@` starts a reference.
