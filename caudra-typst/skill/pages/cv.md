# CV template

A one-page CV: name and contact line, section headings styled by a show rule, and entries with the role on the left and dates on the right.

Start from it, then edit the `data` block at the top of the new file:

```js
await typst.new("cv.typ", { template: "cv" });
```

The `data` block holds:

- `name`, `headline`, and `contact`: the contact line's parts, which may be strings or `link(...)`.
- `profile`: a short paragraph, as content.
- `experience` and `education`: arrays of entries, each `(role, place, dates, points)`. `points` is an array of content, shown as bullets when there are several.
- `skills`: an array of `(area, list)` pairs.
- `accent`: the color of the headings and bullets.

How it is built:

- `show heading.where(level: 1): it => ...` turns every `= Section` into small caps with a rule underneath.
- `entry(...)` lays out one position with `grid`, so every entry lines up the same way, and `breakable: false` keeps an entry on one page.
- `set page(margin: ...)` is narrower than the default because a CV should fit on one page.

Adapting it:

- Check with `typst.preview` that it still fits on one page after editing. Shorten points before shrinking the text.
- A one-element array needs a trailing comma: `points: ([Only point],)`.
- Write an email address in content as `maya\@example.com`, or use `link("mailto:...")`.
