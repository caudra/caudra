# Slide style

The audience reads a slide from across a room in a few seconds. Big type, few words, one idea per slide and the same layout on every slide make that possible.

## Type scale

| Role | Size | Where |
|---|---|---|
| Deck title | 96 px | title slide |
| Slide title | 72 px | x 120, y 100 on every slide |
| Heading | 48 to 56 px | column heads, section subtitles |
| Bullets | 48 px | lists under a title |
| Body | 32 to 40 px | labels, columns, captions in a diagram |
| Caption | 24 px | sources, footers, axis notes |
| Display | 200 to 240 px | one big number or a section number |

Text and labels on a slide take 32 px unless they give `fontSize`. `drawing.slides` reports text under 24 px on a 1920-wide slide, so 24 px is the floor, never the default.

A `text` element never wraps. A line takes about 0.55 times the font size per character, so the 1680 px content width holds about 40 characters at 72 px, 60 at 48 px and 75 at 40 px. Shorten the title or break the line with `\n` before it reaches the margin. A shape's `label` wraps on its own to the shape's width.

## Fonts

Set `fontFamily` on a `text`, or inside a `label` object. Use one family for the whole deck, plus a code font where code appears.

| `fontFamily` | Font | Use |
|---|---|---|
| `5` | Excalifont, hand-drawn (the default) | workshops, team talks, sketches |
| `6` | Nunito, a plain sans-serif | business and customer decks |
| `8` | Comic Shanns, monospaced | code, commands, file names |
| `7` | Lilita One, heavy display | big titles and numbers only |

Excalifont and Nunito lack arrows, check marks and most math symbols, such as `→`, `✓` and `≤`. Another font draws them, and they look out of place. Write words ("to", "yes", "at most"), or draw an `arrow` element. Bullets (`•`), dashes, `×`, `€` and `%` are in every family.

## Shapes

- `roughness`: `0` draws clean lines, `1` (the default) a light hand-drawn wobble, `2` a rough sketch. Pair `0` with Nunito for a crisp deck, and keep the default with Excalifont.
- `fillStyle`: `solid` reads best on a slide and is the default here. `hachure` and `cross-hatch` suit a sketch, but they make labels harder to read.
- `strokeWidth`: `2` by default. Use `4` for a line or arrow the eye should follow.
- `strokeStyle: "dashed"` marks something optional, planned or outside the system.
- `roundness: { type: 3 }` rounds a rectangle's corners, as the editor's round edges option does.
- `opacity` from 0 to 100 dims an element. Prefer a lighter color to low opacity for text.

## Palette

Excalidraw's own colors, as stroke and fill pairs. A shape takes the stroke for its outline and label, and the fill for `backgroundColor`. Text takes its color from `strokeColor`.

| Meaning | Stroke | Fill |
|---|---|---|
| Text, outlines | `#1e1e1e` | |
| Secondary text, captions | `#343a40` | |
| Neutral lines, grid | `#868e96` | `#e9ecef` |
| Main accent, "ours" | `#1971c2` | `#a5d8ff` |
| Good, after, chosen | `#2f9e44` | `#b2f2bb` |
| Attention, cost, warning | `#f08c00` | `#ffec99` |
| Bad, before, risk | `#e03131` | `#ffc9c9` |
| Second accent | `#6741d9` | `#d0bfff` |

Give each color one meaning and keep it for the whole deck. One accent color plus green and red for comparisons is enough for most talks.

Present follows the web UI's theme, and `drawing.render` and `drawing.export` take `theme: "dark"`. The dark theme inverts the colors as Excalidraw's dark mode does: dark text turns light and pastel fills turn deep. A shape filled with `#1e1e1e` becomes a bright block, and white text on a dark fill turns dark on light. The pairs above read in both themes. Check the deck once with `drawing.render(path, { theme: "dark" })`.

## Spacing and alignment

- Keep 80 px clear on every side, and start text at x 120. Only background bands and full-bleed shapes may touch the edge.
- Put the title at the same place on every slide: x 120, y 100.
- Line elements up on shared edges: one left edge for bullets (x 160), one top edge for a row of boxes. Use multiples of 20 for positions and sizes.
- Space bullets about 2.5 times their font size apart: 120 px at 48 px, 100 px at 40 px.
- Leave at least 60 px between boxes in a diagram, so the arrows between them have room for a head.
- Center a lone figure, quote or number on x 960 with `textAlign: "center"`.

## Content

- One idea per slide. When a slide needs a second idea, it needs a second slide.
- The title states the takeaway as a short sentence: "Every page waits on the same query" rather than "Database load".
- At most six lines of text and about 40 words. `drawing.slides` reports more than 80 words.
- At most six boxes in a diagram and five bullets in a list.
- Numbers carry units and a comparison: "1.8 s at peak, target 0.5 s".
- What you will say goes in `notes`, never on the slide. See `slide-decks/notes-and-steps`.
- Cite a source in a 24 px footer at y 950 when a slide shows data or a quote.
