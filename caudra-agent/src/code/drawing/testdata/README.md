# Drawing limit vectors

`drawing-limits.json` holds drawings at and past each bound the web UI's gate keeps, with the verdict each gets. The gate is `openDrawing` in `caudra-serve/web/client/src/drawing/scene.ts`, and `scene.test.ts` beside it runs every case. The `drawing` module must give the same verdicts.

The web code is the reference:

- `scene.ts`: the checks, and the order they run in.
- `restore.ts`: what the pinned Excalidraw's restore makes of an element.
- `work.ts`: the work estimate.
- `image-size.ts`: how the gate reads an image's type and size.
- `limits.ts`: every bound and cost.
- `fonts.ts`: the code points the fonts the web UI serves hold, by font family. `drawing-fonts.json` here holds the same runs, first and last code point, and `caudra-serve/web/src/media/drawing-fonts.test.ts` checks both against the pinned package and the font files.

This file lists what a second implementation must match to reach the same verdict on every file.

## A case

| Field | Meaning |
| --- | --- |
| `name` | The case's name. |
| `elements` | The drawing's `elements` list. |
| `files` | The drawing's `files` object. Absent means `{}`. |
| `text` | The whole file, for a file `serde_json` refuses or reads another way, which this file cannot hold as JSON, or one whose numbers are spelled a way that matters, such as `1.0`. It replaces `elements`, `files`, and `prefix`. |
| `prefix` | Text before the JSON. Only the byte order mark case has one. |
| `indent` | For a case without `text`, the string the JSON is indented by, such as two spaces as the editor saves a file. Absent means the JSON is written compact. |
| `bytes` | The file's size: pad the JSON with spaces to this many bytes. Every case with a `total` has one, since the estimate prices the file's size. Each case's JSON, written compact or with its `indent`, fits within it. |
| `expect` | `opens`, or the key of the refusal (below). |
| `omitted` | For a drawing that opens, how many elements a picture draws as empty boxes or plain frames, by kind, in the order the note names them. Absent means the picture is whole. |
| `total` | The work estimate in microseconds, bit for bit, as the estimate answers it when it stops. Only two kinds of case have one. The work bound's neighbours are pairs of drawings a step of one cost apart, one at most the bound and one past it. In `work_exactly_at_limit`, the total is the bound itself, and its pair's width is the next double. The cases named `estimate_stopped_…` pin where the estimate stops, past the bound. |

Anywhere in `elements` or `files`, `{"repeat": x, "times": n}` stands for `n` copies of `x`. A repeated string joins its copies into one string. A repeated list gives its items `n` times over, in order. Inside a list, a repeated list's copies go in place of the `repeat` object.

`{"nest": n}` stands for `n` lists, each holding the next, and the innermost one empty. A deep case cannot hold its lists as they are, because this file nests them one level deeper than the drawing does, past what `serde_json` reads.

Without `text`, the file is `{"type":"excalidraw","version":2,"source":"test","elements":…,"appState":{},"files":…}` with no whitespace, as `JSON.stringify` writes it. With `indent`, it is what `JSON.stringify(drawing, null, indent)` writes: each entry of an object and each item of a list that is not empty on a line of its own, after a line feed and `indent` once for each level it nests, a space after each key's colon, and each closing bracket or brace on a line of its own at its parent's level. `serde_json`'s `PrettyFormatter::with_indent` writes the same bytes.

## Refusal keys and their order

A file with several problems gets the first refusal below. Keys named like a field of `DRAWING_LIMITS` refuse past that bound. "Over" means strictly greater, so a value at a bound passes.

1. `bytes`: the file is over 16 MiB.
2. `byteOrderMark`: its bytes start with EF BB BF.
3. What `serde_json` refuses or reads another way, anywhere in the file, in the order the text holds it:
   - `depth`: lists and objects nest over 127 levels deep, counting the file's own object.
   - `loneSurrogate`: an escape of one half of a surrogate pair without the other, in a key or a value. An escape from `\ud800` to `\udbff` must be followed at once by one from `\udc00` to `\udfff`, and one from `\udc00` to `\udfff` must follow one from `\ud800` to `\udbff` at once.
   - `numberRange`: a number a browser reads as Infinity or -Infinity, such as `1e309` or a 309-digit integer. A number whose magnitude is at least `2^1024 - 2^970` rounds to Infinity. A number that underflows, such as `1e-400`, reads as 0 and passes.
   - `rawValueKey`: an object key that reads as `$serde_json::private::RawValue` once its escapes are read, such as `"\u0024serde_json::private::RawValue"`, whether or not it is the first key of its object. With the `raw_value` feature, `serde_json::Value` reads an object whose first key is this one as the JSON its value's string holds, and fails when the value is not a string or more keys follow. The `drawing` module must refuse the key wherever it stands, with a map visitor of its own.

   The gate reads these from the text before it parses it. So a text that is also not JSON can get one of them where `serde_json` reports a syntax error first.
4. `notDrawing`: the text is not JSON, not an object, its `type` is not `"excalidraw"`, it has no `elements` list, or an element is not an object. The cases cover a file cut short inside a string, which holds no lone surrogate however it ends.
5. `elements`: over 20,000 elements.
6. `unknownType`: an element whose `type` is not a type the pin knows. A `type` that is not a string counts as the type `""`. The reason names the first 5 distinct types in file order and counts the rest.
7. The first element in file order with a problem, deleted elements included. For that element, the first of:
   1. `fieldType`: a field of another type, checked in the order of `TYPED` in `scene.ts`. A missing field passes. Integers compare by value, so `2.0` and `2e0` are 2, and a safe integer is within ±(2^53 − 1). `fixedSegments` reads the arrow's own points: each segment's `index` is an integer from 1 to the number of points less 1, and 0 points count when `points` is not a list.
   2. `bindings`: a `boundElements` or `boundElementIds` list over 1,000 entries.
   3. `coordinate`: `x`, `y`, `width`, `height`, `angle`, `fontSize`, `baseHeight`, or `maxHeight` is not a number within ±100,000, or a path's `points` holds anything but pairs of such numbers.
   4. `noPoints`: a `line`, `arrow`, or `freedraw` without a `points` list.
   5. `points`: a path over 10,000 points.
   6. `linearSpan`: a `line`, `draw`, or `arrow` whose points reach over 75,000 across or down. With fewer than two points, its larger side counts.
   7. `fillStyle`: a truthy `fillStyle` other than `hachure`, `cross-hatch`, `solid`, or `zigzag`.
   8. `strokeStyle`: a `strokeStyle` that is not null and not `solid`, `dashed`, or `dotted`.
   9. `strokeWidth`, then `roughness`: a value that is not null and not a number from 0 to 100, then from 0 to 10.
   10. `textBytes`: a `text`, `originalText`, or `link` that is not null and is not a string of at most 64 KiB.
   11. `frameName`: a frame's `name` that is not null and is not a string of at most 800 characters.
   12. `index`: an `index` over 300 characters.
   13. `imageScale`: an image whose truthy `scale` is not two entries of 1 or -1.
   14. `nonImageScale`: any other element that has a `scale` key whose value is not two entries of 1. A `scale` of `null` counts, since restore keeps it and the editor's canvas reads it. The numbers compare by value, so `1.0` and `1e0` are 1.
   15. For a text: `legacyFont`, `fontSize` (0 or less, or over 100,000), `lineHeight` (outside 0.5 to 5), then `noSize` (a live text of `width` 0 and `height` 0 whose text is not empty).
   16. `markStack`: a live element whose drawn text, as a string decomposed to NFD, holds more than 4 combining marks (general category `Mn` or `Me`) in a row, where format characters (`Cf`) between two marks do not end the row. The drawn texts are a `text`'s `text` and `originalText`, a `frame`'s or `magicframe`'s `name`, and an `embeddable`'s `link`, which its box writes out as restore leaves it. Restore's `normalizeLink` runs the link through sanitize-url 6.0.2, and the gate reads it after the same three steps, in this order. First, each `&#` followed by a word of one or more ASCII letters, digits, or `_`, and by a `;` when one follows, becomes one UTF-16 code unit: the word read as a JavaScript number, truncated, modulo 65,536. A word reads as a number when it is decimal digits, leading zeros allowed, with an optional `e` or `E` and more digits, or `0x`, `0o`, or `0b` (either case) and digits of that base, rounded to the nearest double before the modulo. `Infinity`, any other word, and a value that rounds past the double range give 0. So `&#769;`, `&#0x301;`, `&#66305;`, and `&#769e0;` all give U+0301, and `&#x301;` gives U+0000. Second, each `&newline;` and `&tab;`, in any ASCII case, goes, matched left to right once. Third, every U+0000 to U+001F, U+007F to U+009F, U+2000 to U+200D, and U+FEFF goes, so marks they split join up. Two code units in a row that form a surrogate pair are one code point, and a lone one is no mark. Restore also trims the link, writes `"` as `&quot;`, and gives some schemes `about:blank`. None of these lengthens a run of marks, and the gate leaves them out. An `iframe`'s box writes a fixed label, and no other element draws its `link`. The marks after a zero-width non-joiner still stack on the letter before it. The picture frames a text by its advance and line height, and a stack of 6 marks inks past that frame at a device pixel ratio of 0.5. Ordinary accented Latin, Vietnamese, Hebrew with cantillation, Arabic, Thai, Devanagari, and Tibetan stack at most 4. The categories and NFD are Unicode 17.0's, the version both pinned browsers and Bun use. A port uses 17.0's tables, so a code point that 17.0 leaves unassigned, such as a mark that Unicode 18.0 adds, counts as no mark. A browser on a later version counts such a mark and may show the drawing as text.
8. `bindings`: over 1,000 texts, deleted ones included, whose `containerId` names one id. The 1,001st in file order names it.
9. Labels. The editor restores a file with its bindings repaired and the export does not, so each check below refuses what that repair changes. The repair visits elements in file order, so each check holds for every element that holds an id, deleted ones included. The checks run in this order, each only when no element fails the one before:
   1. `twoLabels`: a drawn element named as the label holder of two or more texts, through their `containerId` or the `text` entries of its `boundElements`.
   2. `sharedLabel`: a drawn text named as the label of two or more drawn elements, the same way.
   3. `oneSidedLabel`: a drawn text that an element lists while the text's `containerId` is not that element's id, or whose `containerId` names a drawn element that does not list it. An element lists the ids restore reads as bound to it: those of a truthy `boundElementIds`, else the `id` of each `boundElements` entry, whatever its `type`. The editor links the two both ways.
   4. `labelAngle`: a drawn text whose `containerId` is not empty and whose `angle` differs from the one the editor gives it for any element that holds that id: 0 on an `arrow`, else that element's `angle`. With no element holding the id, it must be 0. A missing or null angle is 0.
   5. `stickyColour`: a drawn text whose `containerId` is the id of a `stickynote`, unless its stroke colour is `#` and 3 or 6 hex digits, and each such note's stroke colour is the same string. An element's stroke colour is its `strokeColor`, or `#1e1e1e` when that is missing, null, or empty. The editor gives a transparent label its note's colour and the note its label's.
   6. `undrawnLabel`: a drawn element the renderer never draws, such as a text its container lists but not as its first `text` entry. Then the first drawn element in file order whose label in a picture, as **Labels** in [Which elements draw](#which-elements-draw) gives it, is not the one the editor draws. The editor repairs the element's `boundElements` first. In order, it skips an entry whose `id` is empty, names no element, or names one an earlier entry named, then drops one whose element is not drawn. An id names the first element in file order that holds it, deleted ones included. The editor's label is the element the first `text` entry left names. The reason names the picture's label, else the editor's.
10. `elbowRoute`: the first drawn `arrow` in file order whose `elbowed` is `true`, whose points are not at right angles, and that no binding holds. The points are at right angles when each point's `x` or `y` is less than 1 from the point before it. A `startBinding` or `endBinding` holds the arrow when it is an object whose `elementId` is the id of an element in the file, deleted ones included. The editor routes such an arrow again, and a picture draws its points as they are.
11. `crop`: in file order, the first drawn image element whose image draws and whose `crop` leaves its pixels. A crop must have `x` and `y` of 0 or more, `width` and `height` over 0, and stay within the image.
12. `work`: the estimate is not finite, or is over 1,500,000.

## What restore fills in

The checks and the estimate read each element as the pinned restore leaves it:

- **Stroke width:** the number, or 2 when it is 0 or missing.
- **Font size:** a legacy `font` such as `20px Virgil` sets it from its first word, which must be decimal digits, with an optional fraction, then `px`. Without `font`, it is `fontSize` when that is a finite number, else 20.
- **Line height:** a truthy `lineHeight` as is. Otherwise, a truthy `height` divided by the text's lines and font size, when that is finite and over 0. Otherwise the font's own, between 1.15 and 1.25, which goes unchecked.
- **Text:** a string, else empty.
- **Paths:** a `line`, `draw`, or `arrow` with fewer than two points gets `[[0, 0], [width, height]]`. A `freedraw` keeps what it has.
- **Boxes:** negative sizes become positive, with the position moved to the left or top edge. A sticky note is at least 75 wide, and at least as tall as `baseHeight`, else `maxHeight`, else its height, else 250, and never under 75.
- **Missing fields** pass every type check. Where restore fills in a default for `null`, `null` passes too.

## Which elements draw

- **Drawn:** an element is drawn when it is not deleted, not invisibly small, and not a text whose text is empty. Invisibly small means a path of fewer than two points, an arrow of two points within 0.1 of each other both ways, or any other element whose `width` and `height` are exactly 0 as the file holds them.
- **Ids:** among live elements, an id names the first element that holds it, since restore renames later duplicates. The id names nothing when that first element is not drawn.
- **Labels:** the renderer skips a text whose `containerId` names a drawn element. Then it draws every drawn element, and the text that the first `text` entry of the element's `boundElements` names. A truthy `boundElementIds`, an `iframe`, or an `embeddable` draws no label.
- **Pricing:** the estimate prices each drawn element as many times as it is drawn, and each element that is not drawn once, at `undrawn`.

## Text lengths

- **UTF-8 bytes:** the file's size, and each `text`, `originalText`, and `link`.
- **UTF-16 code units:** a frame's name, an `index`, each `dataURL` the file size leaves out, and the characters the estimate prices in texts, frame names, and embed labels.
- **Lines:** CR LF, CR, and LF each end one line, so `a\r\nb` is two lines.
- **Reasons:** a reason quotes at most 200 code points of the file's own text. Reasons are not part of a verdict.

## Images

- **Order:** image elements are read in file order, drawn ones only. The first element that names a file id reads that file, and later elements reuse what it read. A file that draws adds its pixels to the drawing's total in that order.
- **Lookup:** only the own keys of `files` count, so `__proto__` and `constructor` are plain ids. A missing, null, or empty `fileId` never matches a file.
- **`elsewhere`:** no record under the id, a record that is not an object, or a `dataURL` that is not a string starting with `data:`.
- **`unread`:** the URL has no `;base64,` within its first 256 characters, or has a comma before it. Or the base64 is not whole: its length is not a multiple of 4, a character falls outside the standard alphabet, more than two `=` pad it, or anything but its end holds `=`. The bits past its last byte go unchecked. Or the bytes are not a whole PNG, JPEG, GIF, or WebP, or declare a width or height of 0.
- **Type:** the bytes' signature sets the type, and the record's `mimeType` is ignored.
- **Size:** the most pixels across and down that the image or any of its frames reaches.
  - PNG: the IHDR size, and each `fcTL` frame's offset plus size. Chunks must run whole from IHDR to IEND with at least one IDAT, and the IHDR must give a colour type and bit depth that PNG defines. An `fcTL` chunk holds at least 26 bytes and an `fdAT` chunk at least 4. CRCs go unchecked.
  - GIF: the logical screen, and each image descriptor's offset plus size. Blocks must run whole to the trailer with at least one frame.
  - WebP: the `VP8X` canvas, each `VP8 ` or `VP8L` bitstream, and each `ANMF` frame's offset times 2 plus its size. Chunks must run whole to the end the RIFF header declares, each with its padding byte when its length is odd, with at least one image. A `VP8X` chunk holds at least 10 bytes. A bitstream must declare its size: a `VP8 ` chunk holds at least 10 bytes with `9D 01 2A` from its fourth, and a `VP8L` chunk at least 5 bytes starting with `2F`. Every chunk of an `ANMF` frame, from its 17th byte to its end, `ALPH` among them, must run whole within the frame by the same rules. The first `VP8 ` or `VP8L` among them must declare a size within the frame's, so a frame of fewer than 16 bytes holds none.
  - JPEG: the largest size any SOF segment declares. Segments and scans must run whole to EOI, and an SOF segment's length is at least 8.
- **What the estimate reads:** besides the size, each image's structure gives:
  - `bytes`: the file's bytes, decoded from base64.
  - `frames`: a PNG's `fcTL` chunks, a GIF's image descriptors, or a WebP's bitstreams and `ANMF` frames, and at least 1. A JPEG has 1.
  - `scans`: a JPEG's SOS segments. Other types have 0.
  - `inflated`: for a PNG, the bytes the rows of its image inflate to: each row is a filter byte, then its pixels at the bits the colour type and depth give them, rounded up to whole bytes, row by row in each Adam7 pass when it is interlaced. Browsers draw only the first frame of an animation, so when the first `fcTL` comes after an IDAT, the image is not part of the animation, and the rows of that first frame, at its `fcTL` size, count too. Other types have 0.
  - `interlaced`: a PNG whose IHDR sets interlace method 1.
- **`large`:** width times height is over 16,000,000.
- **`past`:** the pixels of the files that drew before it, plus its own, are over 32,000,000. An image past the total takes no pixels, so a smaller one after it can still draw.
- **Counts:** `omitted` counts elements, not files.
- **Order of kinds:** `embeds` and `aiFrames` come first. The image kinds follow in the order the file first gives each.
- **Decoding:** the browser then decodes each image, and an image that fails counts as `unread` too. The vectors hold only what a file's structure gives.

## The estimate

`drawingWork` in `work.ts` is the formula. To reach its total bit for bit:

- **Numbers:** compute in IEEE 754 binary64, in the order `work.ts` does.
- **Parts:** each part sums its costs element by element, in file order over drawn elements. The estimate multiplies each element's cost by its draws before adding it, and prices an image's file once per file id, by its type, `bytes`, pixels, `inflated`, `scans`, `frames`, and `interlaced`.
- **Image cover:** after the elements, `images` adds `imageCoverPixel` times the picture pixels that images cover, at most `pixels` (4,000,000). Each drawn `image` covers its box's `width * height * scale * scale * draws`, summed in file order, even when its file is missing or unread.
- **Font family:** a text with a legacy `font` takes the family its second word names, split at each space: `Virgil` 1, `Helvetica` 2, `Cascadia` 3, `Excalifont` 5, `Nunito` 6, `Assistant` 10, and 5 for any other word or none. Any other text takes its `fontFamily`, and null when it has none. Frame names and web embeds' labels draw in family 2.
- **Fonts and glyphs:** after the elements, the `text` part adds what fonts and glyphs cost. Walk the draws in the order `drawCounts` makes them, and take each text, frame name, and web embed's label with the family and size `drawnText` gives it. `px` is that size times the picture's scale, and a cost at `px` is `min(most, max(least, px * pixel))`.
  - A font is a family at a size. Null and each number are different families, and numbers compare by value. The first draw in each font adds `newFont`.
  - A code point is served when `drawing-fonts.json` lists it for the family. A family the file does not list, such as 2, serves none. The estimate skips CR and LF.
  - Each draw of a code point adds `servedCharacter` or `unservedCharacter` at `px`, by whether it is served.
  - The first draw of each code point in each font adds `servedGlyph` or `unservedGlyph` at `px`, by whether it is served.
- **Freehand strokes:** each drawn `freedraw` adds to `points` its points times `freedrawPoint`, plus its `measures` times `tailMeasure`, plus, when its ends meet as **Loops** says, `n * (n - 1) / 2` times `simplifyTest`, where `n` is its points. The pin runs a recursive Douglas-Peucker `simplify` over such a stroke before it builds the fill curve, background or not, and `n * (n - 1) / 2` bounds the distances it measures. It adds to `outlines` its outline's `P` points times `outlinePoint`, plus `P * P * outlineSquared`, plus `P * px * outlineCrossing`, plus `px * freedrawPixel`, in that order, where `px` is `2 * length * scale` and `length` sums `|dx| + |dy|` over the stroke's segments. [Freehand outlines](#freehand-outlines) gives `P` and `measures`.
- **Paths:** one price covers every `line`, `draw`, and `arrow`, rounded or sharp, elbowed or not, open or closed, however long its segments, and the shapes rough.js draws as paths: each `rectangle`, `diamond`, `ellipse`, `iframe`, and `embeddable`. The pin draws a rounded path as a curve through its points, a sharp one as one subpath per segment, twice, each with round caps as wide as the stroke, and an elbow arrow with its corners' control points moved. The price bounds the costliest of these, and **Sampled paths** adds to it for an elbow arrow or a rounded shape. `n` is a path's points, and `length` sums `|dx| + |dy|` over its segments. A path's vertices `v` are its `n`, a shape's are 1, and any other element has none.
  - **Rule:** with `w = strokeWidth * scale`, `points` adds `n * (linearPoint + length * scale * linearCrossing)` for a path. An element whose `length` or `v` is above 0 adds `drawn * strokePixel + drawn * max(1, w) * coverPixel + v * (w * strokePoint + strokeOffset * scale * roughOffset)` to `outlines`, where `drawn = 2 * length * scale` and a shape's `length` is `2 * (width + height)`. A filled element with no pattern (a `fillStyle` other than `hachure`, `cross-hatch`, or `zigzag`) adds `v * length * scale * fillCrossing + v * fillOffset * scale * roughOffset` to `overlapping fills`, after its area. An `iframe` or `embeddable` is priced as filled in its own `fillStyle`, whatever its `backgroundColor`. The renderer does not always draw that fill. The export paints an iframe or embed whose background and stroke are both transparent with solid grey at roughness 0, which the price of any `fillStyle` covers. It paints an iframe whose background alone is transparent in its own `fillStyle`. Compute each sum left to right in binary64, each product in the order written. A `freedraw` has `v = n` for its fill and its own outline price under **Freehand strokes**.
  - **Ellipses:** an `ellipse` whose stroke may draw a pixel wide, where `stroked * (scale * 1.01) >= 1`, also adds `4 * (10 + 0.95 * sqrt(sqrt(width * width + height * height))) * ellipsePoint` to `outlines`, after its outline price above. rough.js samples an ellipse in `ceil(max(9, 9 / sqrt(200) * sqrt(2 * PI * sqrt((width * width + height * height) / 8))))` steps, one pass of four points a step at roughness 0 or up to two passes of one point a step otherwise, and the stroker widens each point of a stroke a pixel wide or more. The pin turns the second pass off for a `dashed` or `dotted` stroke, and the price stays the same for every style. `stroked` is `strokeWidth`, plus 0.5 when `strokeStyle` is `dashed` or `dotted`, since the pin strokes those 0.5 wider, and 1.01 is how far the export's scale may pass the one the estimate priced (`scaleSlack`). Round `scale * 1.01` first, as the renderer does when it bounds the scale it draws at. Rounded left to right, `stroked * scale * 1.01` can come one bit under 1 where this product is exactly 1. A filled `ellipse` with no pattern adds the same points times `ellipseFillPoint` to `overlapping fills`, right after the fill terms of **Rule**, whatever its stroke. rough.js samples the ellipse again for a solid fill, and a pattern fills the points it sampled for the outline. `sqrt(sqrt(x))` takes two correctly rounded square roots.
  - **Sampled paths:** the pin draws an elbow `arrow`, and a `rectangle`, `diamond`, `iframe`, or `embeddable` that restore rounds, through rough.js's `path`, which samples the outline at a flatness of 1 and runs `simplify` over the samples, background or not. Restore rounds an element whose `roundness` is an object, and one whose `roundness` is falsy, as **Truthiness** defines it, and whose `strokeSharpness` is `"round"`, the spelling older files use. Such an element then adds `t` times `simplifyTest` to `outlines`, after its outline price and the **Ellipses** term. An elbow arrow's `t` is `s * (s - 1) / 2` with `s = 10 * n`: its corners are at most 16 across, so each point adds fewer than 10 samples, and on a staircase each split falls near one end, so `simplify` can measure close to all of those distances. A rounded shape's `t` is `s * sqrt(s)` with `s = 13 + 4 * sqrt(width + height)`. `s * sqrt(s)` is a measured envelope, not a proven bound. The sweep sampled the pin's own outlines, with a diamond's corners at `floor(width / 2) + 1` and `floor(height / 2) + 1`. Sides ran from 0 to 100,000, sub-unit and very unequal ones included, except a shape with both sides 0, which restore drops. Over each roundness type with radii from 0 to 100,000 and roughness from 0 to 10, a rounded shape sampled under `0.98 * s` points and `simplify` measured under `0.66 * s * sqrt(s)` distances.
  - **Offsets:** rough.js moves each point of a path by up to an offset on each axis, at random, before it draws through them, and the offset does not shrink when the points are close. `r` is the element's `roughness`, or 1 when it is missing or null. A pass moves a point by at most `r * spread * (1 + growth * r)`, computed in that order. The outline's first stroke has `spread` 2 and `growth` 0.2, its second 2.3 and 0.22, and `strokeOffset = 0 + first + second`: a curve moves its points by `r` and `1.5 * r` at most, a straight segment its ends and control points by `2 * r`, and an elbow corner its control points by `2 * r` and `2.3 * r`. A straight segment `d` long also bows: its control points move sideways by up to `r * d / 100` more. That lengthens the curve by under `8 / 3 * (r / 100) ** 2` times `d`, under 3 percent at roughness 10, and the estimate leaves it out. The estimate prices both strokes even when a dashed or dotted style draws one. `fillOffset` is the pass with `spread` 1 and `growth` 0.2 at `r + 0.8` in place of `r`, or 0 when `r` is 0. That bounds a curve's fill, and a polygon's fill moves its points by `2 * r`, which is never more. The pin lowers the roughness of some small elements, and the estimate prices the roughness the file gives, which is never lower.
  - **Patterns:** a pattern on a `freedraw`, `line`, or `draw` scans `m = 1 + sqrt((n - 1) * (5.7 * length + (n - 1)))` edges in place of the `n` points, because that bounds the points rough.js samples on the curve. Before the pattern's cost, `fill patterns` adds `m * (m - 1) / 2` times `simplifyTest` for the `simplify` the pin runs over those samples. `sqrt` is correctly rounded in every engine and in Rust. rough.js samples a pattern before it moves any point, so a pattern adds no offset.
  - **Measured:** one sharp 10,000-point line two units a step at roughness 0 drew in 0.57 s with a stroke 1 wide, 1.9 s 4 wide, and 10.5 s 100 wide in Chromium, and a little faster in Firefox. Over that line at every width from 1 to 100, and over the elbow, zero-length, and tiny-step paths measured in both engines, the estimate came to at least 1.08 times the time. A higher `strokePoint` would refuse ordinary diagrams of 5,000 elements. For roughness, the time over the same curve at roughness 0 came to at most 2.75 µs per point per pixel of offset, at roughness 2 with a stroke 10 wide, and to at most 0.6 at roughness 10. `roughOffset` rounds it up to 3.
- **Sticky notes:** a `stickynote` is never filled as a shape is. It adds `width * height * scale * scale * stickyNotePixel` to `overlapping fills`, whatever its background, where `width` and `height` are its box as restore leaves it. The pin fills the note's shadow and then the note, a transparent one too, and strokes its edge clipped to the note. The price charges the whole area for each of these passes, which covers the clipped edge stroke.
- **Undrawn paths:** after the `text` part, `points` adds `restorePoint` times the points of every `line`, `draw`, `arrow`, and `freedraw` that is not drawn, counted as the file lists them.
- **Restore work:** the estimate prices bindings over all elements, then twice over live ones, and elbow routes over all elements. `elements` adds the routes, then `undrawn` times the elements that are not drawn, then the count of all elements, deleted ones included, times the length of the longest `index`, times `indexCharacter`.
- **File size:** `file size`, added last, is `fileByte` times the file's tokens, plus `whitespaceByte` times its whitespace, in that order. Its whitespace is the count of the four characters that JSON reads as whitespace between tokens, space, tab, line feed, and carriage return, outside strings. `JSON.parse` and `serde_json` skip exactly these four. Its tokens are the file's bytes, less the length of each `dataURL` that is a string in an object among the values of `files`, less its whitespace. The length of a file's `dataURL` stays in when **Images** reads that file and it shows as `unread`, `large`, or `past`: the estimate has decoded its base64 and walked its structure, and prices those bytes as file bytes. A space inside a string is part of a token, and a string cannot hold a raw tab, line feed, or carriage return. A long string parses at little cost, while the costliest JSON, such as millions of empty objects, costs about `fileByte` a byte. Whitespace costs at most `whitespaceByte` a byte, however it runs.
- **Total:** start from `picture` (100,000), then add the parts in the order `work.ts` first adds to each, even a cost of 0. `elements` comes first and `file size` last.
- **Stopping:** the estimate checks its total before each drawn element, before each draw of a text, frame name, or web embed's label in the walk over fonts and glyphs, and once that walk ends. It stops at the first check whose total is over 1,500,000 or is not a number, and answers that total. A check's total is the **Total** above over the parts added so far. Within the walk, `text` holds what the walk has added so far on top of what the elements added. No cost is below 0, and adding 0 or more to a double never lowers it, so stopping refuses exactly the drawings the whole estimate would. Stopping also bounds the estimate's own time: each code point a text draws costs at least 4, so the walk stops at most one text after it has read 375,000 code points.
- **Area:** the bounds of the drawn elements, leaving out each element that is not a frame and whose `frameId` names a drawn frame. An upright element adds its box, and a rotated one only its centre. Pad by 10 on every side, then take the scale from `pictureScale`.
- **Squares:** compute `x ** 2` as `x * x`.
- **Rounding:** `Math.round` rounds half up. Rust's `f64::round` agrees for the positive lengths here.
- **Loops:** the ends of a line or freehand stroke of 3 points or more meet when `dx * dx + dy * dy <= 64.000000000001`, where `dx` and `dy` are its first point less its last. Such a stroke is closed, and filled when it has a background. The pin compares `Math.hypot(dx, dy)` with 8, which engines need not round correctly. Every engine and Rust round the squares alike, and the slack over 64 covers any error in `Math.hypot`, so the gate prices a fill and a simplify wherever the pin may run one.
- **Largest part:** a refusal names the costliest part added before the estimate stopped. A tie goes to the part `work.ts` added to first.
- **`total` values:** printed as JavaScript prints a double. Parsed as `f64`, they give the same double, so compare them with `==`.

## Freehand outlines

The pinned renderer fills an outline around each freehand stroke, made by perfect-freehand, or by its laser pointer when the stroke's width is constant. `freedrawOutline` in `freedraw.ts` bounds two counts from the stroke alone: `P`, the most points that outline holds, and `measures`, the most segments the laser pointer measures as it takes the stroke's points. The `drawing` module must reach both integers exactly. Follow the steps below in binary64, in the order given. Use only `+`, `-`, `*`, `/`, `sqrt`, `abs`, `min`, and `max`, which every engine and Rust compute alike. Never use `hypot`, `pow`, `sin`, `cos`, or `atan2`.

`len(x, y)` is 0 when `x` and `y` are both 0. Otherwise, with `s = max(|x|, |y|)`, `a = x / s` and `b = y / s`, it is `s * sqrt(a * a + b * b)`. Scaling first keeps a square from underflowing or overflowing. A dot product `u · v` is `u.x * v.x + u.y * v.y`.

### The stroke

- **Points:** the stroke's `points`, two or more, since a stroke with fewer is not drawn.
- **Width:** the stroke width restore gives.
- **Options:** `strokeOptions` when it is an object that is not a list. Its `streamline` when that is a number, else 0.5. The stroke is constant when its `variability` is `"constant"`.
- **Pressures:** a point at index `i` has the pressure `pressures[i]` when `pressures` is a list, `simulatePressure` is not `true`, and the entry is a number. Otherwise it has none.
- **Simulated:** `simulatePressure` is `true` or missing. A `null` or `false` is not simulated.

### Perfect-freehand

A stroke that is not constant has `size = width * 4.25`.

1. **Input.** A stroke of two points reads as five: the first point with its pressure, then `first + (end - first) * (k / 4)` for `k` from 1 to 4, for `x` and `y` alike, without pressures. Any other stroke reads as its points, with their pressures. Call the count `n`.
2. **Kept points.** Let `t = 0.15 + (1 - streamline) * 0.85`. Keep input 0, with its pressure when that is at least 0, else 0.25, distance 0, and run 0. Set `run = 0` and `started = false`. Then for each input `i` from 1 to `n - 1`:
   1. Let `prev` be the last point kept. The position is input `i` itself when `i = n - 1`, else `prev + (input - prev) * t`.
   2. Let `back = prev - position`. When both parts are 0, skip the input.
   3. Let `s = max(|back.x|, |back.y|)`. When `s < 1e-300`, stop: `P = 28 * n + 42`.
   4. Let `u = back / s`, `l = sqrt(u.x * u.x + u.y * u.y)`, and `d = s * l`. Add `d` to `run`.
   5. When `i < n - 1` and not `started`: if `|run - size| <= 1e-9 * size`, stop with `P = 28 * n + 42`. If `run < size`, skip the input. Otherwise set `started`.
   6. Keep the position, with the input's pressure when that is at least 0, else 0.5, the distance `d`, the run, and the direction `u / l`.

   After the loop, the first kept point takes the second's direction. With one point kept, `P = 13`.
3. **Outline.** With `k` kept points, let `total` be the last one's run and `moved(p, d) = min(1, p + (min(1, 1 - v) - p) * (v * 0.275))`, where `v = min(1, d / size)`.
   1. Start `avg` at kept point 0's pressure. For each of the first `min(10, k)` kept points, let `own` be `moved(avg, d)` when simulated, else the point's pressure, and set `avg = (avg + own) / 2`.
   2. Let `least = 0.309 * size`, `most = max(0.01, 0.952 * size)`, and `threshold = 0.5 * size * (1 - 1e-9) - 1e-9`. Set `low = high = avg`, `toward` to kept point 0's direction, `unsure = false`, `inRun = false`, `normal = (0, 0)`, `left = right = 0`, and `corners = sides = 0`.
   3. For each kept point `j` from 0 to `k - 1`, with direction `dir`, distance `d`, and position `pos`:
      - At the last point, add 1 to `corners` when `unsure`, or when `dir · toward >= 1e-12` does not hold. Otherwise add 2 to `sides`. Then end the loop.
      - Let `remaining = total - run`. If `|remaining - 3| <= 1e-9 * (total + 3)`, stop with `P = 28 * n + 42`. If `remaining < 3`, go to the next point.
      - Let `next` be point `j + 1`'s direction and `along = dir · next`. When `along >= 1e-12` does not hold, add 1 to `corners` and clear `inRun`. Then, if `along < -1e-12`, go to the next point. Otherwise set `unsure`. When simulated, also set `low = min(low, moved(low, d))` and `high = max(high, moved(high, d))`. Then go to the next point.
      - Let `x = next.x + (dir.x - next.x) * along` and `y = next.y + (dir.y - next.y) * along`.
      - When `inRun` and `j > 1`: let `step = pos - pos of point j - 1` and `turn = (y - normal.y, normal.x - x)`. Let `change` be `max(|moved(low, d) - low|, |moved(high, d) - high|)` when simulated, else the absolute difference of the pressures of points `j` and `j - 1`, and `grown = 0.9425 * size * change`. Add `max(len(step - least * turn), len(step - most * turn)) + grown` to `left`, and `max(len(step + least * turn), len(step + most * turn)) + grown` to `right`, where `step - least * turn` means `step.x - least * turn.x` and `step.y - least * turn.y`. When `left <= threshold` does not hold, add 1 to `sides` and set `left = 0`. Then do the same for `right`.
      - Otherwise, add 2 to `sides` and set `left = right = 0`.
      - Set `inRun`, `normal = (x, y)`, and `toward = dir`, and clear `unsure`. When simulated, set `low = moved(low, d)` and `high = moved(high, d)`.
   4. `P = 28 * corners + sides + 42`.

### Laser pointer

A constant stroke has `size = width * 1.4`, and `measures` adds up as it goes.

1. **Points.** Skip a point whose `x` and `y` equal those of the last point not skipped. The first point stays as it is, with run 0. Each later one becomes `prev + (point - prev) * (1 - streamline)` when `streamline > 0`, else stays as it is, where `prev` is the point before it as it became. Its run is the previous run plus `len` of the step between them. Call the count `c`.
2. **Measures.** Set `start = 1`. For each `j` from 1 to `c - 1`, let `before` be point `j - 1`'s run and `reach = before - 50 - 1e-9 * (before + 50)`. While `start < j` and point `start`'s run is under `reach`, add 1 to `start`. When `j - start + 1` is at least 2, add it to `measures`.
3. **Outline.** With `c < 3`, `P` is 0 when `size < 0.5`, else 33 for one point and 35 for two. Otherwise, count the corners among points 1 to `c - 2`. Let `b` be the point before less the point, and `a` the point after less the point. With `sb = max(|b.x|, |b.y|)`, `sa = max(|a.x|, |a.y|)`, `b' = b / sb`, and `a' = a / sa`, the point is not a corner only when `sb > 0`, `sa > 0`, and `b' · a' <= 0.25 * sqrt(b' · b') * sqrt(a' · a')`. Then `P = 14 * corners + 2 * (c - 2 - corners) + 48 + 1`, plus 17 when `size > 0.1`, else 1.

### Why the counts bound the pin's

- **Positions match bit for bit.** The simulation moves each point with the same operations in the same order as the pin, so every position is the pin's. Only lengths and directions differ. The pin takes them from `Math.hypot` or from `Math.sqrt` of `**` squares, which engines need not round alike. They differ from the simulation's by a few units in the last place, and a run summed over 10,000 points by under `3e-12` of its total.
- **Each comparison a rounding could flip fails closed.** A run within `1e-9` of the start skip, or a remaining length within `1e-9` of the end skip, gives every point a corner. A dot product under `1e-12` counts a corner. A side's point counts once its movement comes within `1e-9` of the threshold. A laser tail starts `1e-9` of its run early. Each tolerance is over 300 times the rounding it covers. A laser point is a corner unless the segments back and ahead of it meet at 75.5° or more, where the dot product of their directions is at most 0.25. The pin turns a corner only under 75°, or under 37.5° above speed 35, and `atan2` errs by far less than the half degree between.
- **Corners before the last point.** The pin makes a corner where the dot product of a point's direction and the next one's is negative, `ne`. It also makes one where the dot product of the point's direction and `X`, the direction of the last point that was not a corner, is negative, `be`, unless the point before was an `ne` corner, which sets `J`. The end skip drops only points just before the last, so a point before the last follows the point before it. When that point was not a corner, `X` is its direction, and `be` is that point's `ne` test with its factors swapped, the same number in binary64, which failed. When it was an `ne` corner, `J` suppresses `be`. And the first point's `be` dots its direction with itself, since `X` starts there. So before the last point only `ne` makes a corner, and the simulation tests `ne` alone there.
- **The last point.** There the pin tests `be` alone. The simulation counts a corner unless the dot product with its own `X` is at least the tolerance and no unsure point came after `X`, since the pin may or may not have taken that direction as `X`. It ignores `J`, which can only turn a corner into 2 points.
- **Sides.** Between corners, the pin keeps a side's point when it lies over `0.5 * size` from the last it kept, and always at the first two points. From one point to the next, a side's point moves at most the centre's step, plus the turn of the normal times the radius, plus the radius's change. The radius is `size * sin((0.2 + 0.6 * pressure) * π / 2)`, between `0.309 * size` and `0.952 * size` and never under 0.01, and it changes at most `0.9425 * size` per unit of pressure. So between two points the pin keeps on one side, the movement passes the threshold, and the simulation counts one. It counts both sides at the first point of each run. A simulated pressure moves in the same direction as the pressure it starts from, so `low` and `high` hold every pressure the pin may have after an unsure point, and the change is largest at one of them.
- **Fixed counts.** A corner adds 14 a side, the start cap 13, the end cap 29, and a stroke of one kept point 13. A laser corner adds at most 14 and any other point 2. The laser caps add 17 or 1 at the start, 48 at the end, and 1 to close. A laser stroke of one point draws 33 and one of two at most 35. Each count comes from a loop that adds a constant, so every engine runs it the same number of times. The two-point laser stroke is the exception, since `atan2` sets where its loops start.

### What the simulation costs

The gate runs the simulation on every point of every drawn freehand stroke before it draws anything. It takes time in proportion to the points, and it allocates nothing per point. Its own time in a fresh page of headless Chromium and Firefox, on the files the gate admits with the most points, as the median of three runs:

| File the gate admits | Points | Chromium | Firefox |
| --- | --- | --- | --- |
| 718 straight strokes of 1,000 points, 20 wide, 5.94 MB | 718,000 | 56 ms | 83 ms |
| 380 straight strokes of 1,000 points, 1 wide | 380,000 | 34 ms | 41 ms |
| 1,799 smooth strokes of 200 points, 40 wide | 359,800 | 43 ms | 41 ms |
| 27 smooth strokes of 10,000 points | 270,000 | 70 ms | 42 ms |
| 26 constant strokes of 2,000 points within 40 units, 52 million measures | 52,000 | 15 ms | 8 ms |

## JSON and JavaScript values

- **Parsing:** parse the file into `serde_json::Value`, never into a struct that derives `Deserialize`. A struct refuses a duplicate field.
- **Duplicate keys:** the last value wins, in `JSON.parse` and in `serde_json::Value` alike.
- **Features:** `workspace-hack` turns on `float_roundtrip`, `preserve_order`, and `raw_value`, so the `drawing` module parses with all three. The vectors agree with `serde_json` 1.0.154 built with exactly these.
- **`float_roundtrip`:** turn this `serde_json` feature on in `caudra-agent/Cargo.toml`, the crate that holds the `drawing` module. Without it, `serde_json` can read a decimal as the double next to the one `JSON.parse` reads, and a total then differs. `workspace-hack` turns it on now only because `jsonschema` asks for it.
- **Key order:** no verdict depends on the order of an object's keys, so `preserve_order` changes nothing.
- **Not an object:** a `files` that is not an object counts as `{}`, so each image in the drawing is `elsewhere`. An `appState` that is not an object counts as `{}`. Past what `serde_json` refuses, no verdict reads `appState`.
- **Truthiness:** checks that follow restore's `||` treat `false`, `0`, `""`, `null`, and a missing field alike. So `fillStyle: ""` passes, and `lineHeight: 0` falls back to the height.
- **Numbers:** compare by value, whether `serde_json` holds a number as an integer or a float. `1.0` is the roundness type 1 and the flip 1, and `2.0` is format version 2.
- **What `serde_json` refuses or reads another way:** a browser parses three kinds of text that `serde_json` refuses or reads as another value, and the gate refuses all three (`loneSurrogate`, `numberRange`, and `rawValueKey` above):
  - an escape of one half of a surrogate pair without the other, such as `\ud800` alone
  - a number past the binary64 range, such as `1e309`
  - the key `$serde_json::private::RawValue`, however it is spelled

## Read-only

A drawing that opens is also read-only, and every `omitted` kind adds a reason. Three more reasons add one each:

- a format `version` other than 2
- a `startBinding` or `endBinding` with its own `focus` or `gap` field
- an element whose `id` is missing, empty, not a string, or shared
