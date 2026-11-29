import { expect, test } from "bun:test"

import type { ImageSize } from "./image-size"
import { DRAWING_COSTS, DRAWING_LIMITS } from "./limits"
import { openDrawing, overBudget, TOO_COMPLEX } from "./scene"
import { drawingWork, pictureScale, type FileBytes } from "./work"

const VIEW = { pixels: DRAWING_LIMITS.pixels, side: DRAWING_LIMITS.pictureSide, enlarge: DRAWING_LIMITS.pictureScale }
const CARD = { ...VIEW, pixels: 500_000 }
const ATTACHED = { pixels: 1568 * 1568, side: 1568, enlarge: 1 }
/** How far below the scale that would fill a budget exactly the rounded picture may fall. */
const SLACK = 0.98
/** Scene areas from square to a single line, odd sizes included, so rounding pushes a side up. */
const AREAS = [
  [1000, 1000],
  [2000.4, 1999.6],
  [60_000, 10],
  [10, 200_020],
  [0, 500],
  [0, 0],
  [3, 2],
  ...Array.from({ length: 300 }, (_, index) => [((index * 7_919) % 200_000) + 0.37, ((index * 104_729) % 4_001) + 0.61])
]

test.each([
  ["a viewer", VIEW],
  ["a card", CARD],
  ["an attachment", ATTACHED]
])("a picture for %s stays within its pixels and its longest side once the export rounds each side", (_, { pixels, side, enlarge }) => {
  const sideAt = (length: number, scale: number) => Math.max(1, Math.round(length * scale))
  for (const [width, height] of AREAS) {
    const scale = pictureScale(width, height, pixels, side, enlarge)
    const fill = Math.min(enlarge, side / width, side / height, Math.sqrt(pixels / (width * height)))
    expect({ width, height, area: sideAt(width, scale) * sideAt(height, scale) <= pixels }).toEqual({ width, height, area: true })
    expect(Math.max(sideAt(width, scale), sideAt(height, scale))).toBeLessThanOrEqual(side)
    expect(scale).toBeLessThanOrEqual(enlarge)
    expect(scale).toBeGreaterThanOrEqual(fill * SLACK)
  }
})

const SQUARE = { id: "square", type: "rectangle", x: 0, y: 0, width: 1000, height: 1000, fillStyle: "hachure", strokeWidth: 1, backgroundColor: "#a5d8ff" }
const FRAME = { id: "frame", type: "frame", x: 0, y: 0, width: 1000, height: 1000 }
/** A line of many points one unit wide, and a stroke thin and smooth enough that it costs well within
 * the bound to draw. */
const ZIGZAG = Array.from({ length: 9_999 }, (_, index) => [index % 2, 0])
const THIN = { strokeWidth: 0.1, roughness: 0 }
const LEGACY_BINDING = { elementId: "line", focus: 0, gap: 1 }
const NO_FILE: FileBytes = { tokens: 0, whitespace: 0 }
const TRANSPARENT = "transparent"

function refusal(elements: unknown[], fields: object = {}): string | null {
  return textRefusal(JSON.stringify({ type: "excalidraw", version: 2, elements, ...fields }))
}

function textRefusal(text: string): string | null {
  const opened = openDrawing(text, text.length)
  return "refused" in opened ? opened.refused : null
}

test("text is priced at the size it draws at, whatever its box", () => {
  const glyphs = Array.from({ length: 10_000 }, (_, index) => ({ id: `${index}`, type: "text", x: 0, y: 0, width: 1, height: 1, text: "W", fontSize: 2_000, lineHeight: 1.25 }))
  expect(refusal(glyphs)).toBe(`${TOO_COMPLEX} text`)
})

/** A text of one served code point in a font so small that each glyph cost is at its least. */
const LETTER = { type: "text", x: 0, y: 0, width: 10, height: 25, text: "a", fontSize: 1, fontFamily: 5 }
const letters = (fields: object[]) => fields.map((field, index) => ({ ...LETTER, id: `${index}`, ...field }))
const lettersWork = (fields: object[]) => drawingWork(letters(fields), new Map(), NO_FILE, DRAWING_LIMITS.pixels).total
const { newFont, servedGlyph, unservedGlyph, servedCharacter, unservedCharacter } = DRAWING_COSTS
const UNSERVED_FIRST = unservedGlyph.least - servedGlyph.least
const UNSERVED_DRAW = unservedCharacter.least - servedCharacter.least

test("a font, a family at a size, is priced the first time a text draws in it, with its first glyph", () => {
  expect(lettersWork([{}, { fontFamily: 6 }, { fontFamily: 6 }]) - lettersWork([{}, {}, {}])).toBeCloseTo(newFont + servedGlyph.least)
})

test("a text with a legacy font draws in the font of the family its font names", () => {
  expect(lettersWork([{ fontFamily: 1 }, { font: "1px Virgil", fontFamily: 7 }])).toBe(lettersWork([{ fontFamily: 1 }, { fontFamily: 1 }]))
})

test("a served code point costs each draw, and more the first time a font draws it", () => {
  expect(lettersWork([{ text: "aa" }]) - lettersWork([{}])).toBeCloseTo(DRAWING_COSTS.character + servedCharacter.least, 1)
  expect(lettersWork([{ text: "ab" }]) - lettersWork([{ text: "aa" }])).toBeCloseTo(servedGlyph.least)
})

test.each([
  ["once", [{}], 1],
  ["twice in one font", [{}, {}], 2]
])("a code point the served fonts do not hold costs more each draw and the first time a font draws it, drawn %s", (_, fields, draws) => {
  const glyphs = (text: string) => lettersWork(fields.map((field) => ({ ...field, text })))
  expect(glyphs("中") - glyphs("a")).toBeCloseTo(UNSERVED_FIRST + draws * UNSERVED_DRAW)
})

test.each([
  ["a family the web UI serves no fonts for", { fontFamily: 2 }],
  ["no family", { fontFamily: null }],
  ["a family the pinned version does not name", { fontFamily: 4 }]
])("a text in %s holds no served code point", (_, fields) => {
  expect(lettersWork([fields]) - lettersWork([{}])).toBeCloseTo(UNSERVED_FIRST + UNSERVED_DRAW)
})

test("a text without a family draws in the font of a text whose family is null", () => {
  expect(lettersWork([{ fontFamily: null }, { fontFamily: undefined }])).toBe(lettersWork([{ fontFamily: null }, { fontFamily: null }]))
})

test("a frame's name draws in a family the web UI serves no fonts for", () => {
  const named = (name: string) => drawingWork([{ ...FRAME, name }], new Map(), NO_FILE, DRAWING_LIMITS.pixels).total
  expect(named("a")).toBe(named("中"))
})

test("a glyph costs at most its most, however large its font", () => {
  const costs = [servedGlyph, unservedGlyph, servedCharacter, unservedCharacter]
  const fontSize = Math.max(...costs.map(({ most, pixel }) => most / pixel))
  const glyphs = (text: string) => lettersWork([{ text, fontSize }])
  expect(glyphs("中") - glyphs("a")).toBeCloseTo(unservedGlyph.most - servedGlyph.most + unservedCharacter.most - servedCharacter.most)
})

test("a picture is priced on the area the export frames, which leaves out what a drawn frame clips", () => {
  const children = Array.from({ length: 160 }, (_, index) => ({ ...SQUARE, id: `${index}`, frameId: "frame" }))
  const far = { ...SQUARE, id: "far", x: 99_000, y: 99_000, width: 10, height: 10, fillStyle: "solid", frameId: "frame" }
  expect(drawingWork([FRAME, ...children, far], new Map(), NO_FILE, DRAWING_LIMITS.pixels).area).toEqual({ x: -10, y: -10, width: 1020, height: 1020 })
  expect(refusal([FRAME, ...children, far])).toBe(`${TOO_COMPLEX} fill patterns`)
})

test("a text another element lists as its label is priced each time a picture draws it", () => {
  const label = { id: "label", type: "text", x: 0, y: 0, width: 100, height: 25, text: "W".repeat(100), fontSize: 20 }
  const box = { ...SQUARE, fillStyle: "solid" }
  const work = (elements: unknown[]) => drawingWork(elements as Record<string, unknown>[], new Map(), NO_FILE, DRAWING_LIMITS.pixels).total
  expect(work([{ ...box, boundElements: [{ type: "text", id: "label" }] }, label])).toBe(work([box, label, { ...label, id: "copy" }]))
})

test.each([
  ["is priced with a fill when its ends are 8 apart", 8, true],
  ["is priced with a fill when its ends are a hair over 8 apart, within the room left for Math.hypot's rounding", 8.00000000000003, true],
  ["is priced with no fill when its ends are further apart", 8.000001, false]
])("a line with a background %s", (_, end, fills) => {
  const line = (backgroundColor: string) => ({ id: "line", type: "line", x: 0, y: 0, width: 50, height: 100, points: [[0, 0], [50, 100], [end, 0]], fillStyle: "solid", backgroundColor })
  const work = (backgroundColor: string) => drawingWork([line(backgroundColor)], new Map(), NO_FILE, DRAWING_LIMITS.pixels).total
  expect(work("#a5d8ff") > work("transparent")).toBe(fills)
})

test("a picture whose estimate is no number is too complex, never within the limit", () => {
  const text = JSON.stringify({ type: "excalidraw", version: 2, elements: [SQUARE] })
  const opened = openDrawing(text, text.length)
  if ("refused" in opened) throw new Error(opened.refused)
  expect(overBudget(opened.scene, DRAWING_LIMITS.pixels, { x: 0, y: 0, width: Number.NaN, height: 1 })).toStartWith(TOO_COMPLEX)
})

test("the estimate stops at the first element once its total passes the bound, so the elements after it add nothing", () => {
  const line = { id: "line", type: "line", x: 0, y: 0, points: Array.from({ length: 9_999 }, (_, index) => [index * 5, (index % 2) * 50]) }
  const boxes = Array.from({ length: 100 }, (_, index) => ({ ...SQUARE, id: `${index}`, width: 10, height: 10 }))
  expect(sceneWork([line])).toBeGreaterThan(DRAWING_LIMITS.work)
  expect(sceneWork([line, ...boxes])).toBe(sceneWork([line]))
})

test("the walk over glyphs stops at the first text once the total passes the bound, so the texts after it add nothing", () => {
  const unserved = (count: number, from: number) => String.fromCodePoint(...Array.from({ length: count }, (_, index) => from + index))
  const work = (last: string) => lettersWork([{ text: unserved(12_000, 0x4e00), fontFamily: 2 }, { text: last, fontFamily: 2 }])
  expect(work(unserved(100, 0x4e00 + 12_000))).toBe(work("a".repeat(100)))
})

const STILL_PNG: ImageSize = { type: "image/png", width: 1, height: 1, bytes: 100, frames: 1, scans: 0, inflated: 5, interlaced: false }
const SIXTEEN_MEGAPIXELS = { width: 4000, height: 4000 }

/** Whether a picture of `count` elements, each showing its own image of `size`, is within the work limit. */
function imagesWithin(size: Partial<ImageSize>, count = 1): boolean {
  const elements = Array.from({ length: count }, (_, index) => ({ id: `${index}`, type: "image", x: index * 10, y: 0, width: 10, height: 10, fileId: `${index}` }))
  const images = new Map(elements.map(({ fileId }) => [fileId, { size: { ...STILL_PNG, ...size } }]))
  return drawingWork(elements, images, NO_FILE, DRAWING_LIMITS.pixels).total <= DRAWING_LIMITS.work
}

test.each([
  ["each file, however small", { width: 1, height: 1 }, 2_000, {}],
  ["the Adam7 passes of an interlaced PNG", { ...SIXTEEN_MEGAPIXELS, inflated: 64_004_000 }, 1, { interlaced: true, inflated: 64_007_500 }],
  ["the scans of a progressive JPEG", { type: "image/jpeg", ...SIXTEEN_MEGAPIXELS, inflated: 0, scans: 1 }, 1, { scans: 60 }],
  ["an animated WebP's frames, each of which Chromium finds from the first", { type: "image/webp", inflated: 0, frames: 2_000 }, 1, { frames: 20_000 }]
] as const)("an image is priced by %s", (_, size, count, costlier) => {
  expect(imagesWithin(size)).toBe(true)
  expect(imagesWithin({ ...size, ...costlier }, count)).toBe(false)
})

const sceneWork = (elements: Record<string, unknown>[]) => drawingWork(elements, new Map(), NO_FILE, DRAWING_LIMITS.pixels).total

/** `count` images `side` wide on an outlined square, which sets the picture's area and scale. */
const covering = (side: number, count = 1) => [{ ...SQUARE, backgroundColor: "transparent" }, ...Array.from({ length: count }, (_, index) => ({ id: `${index}`, type: "image", x: 0, y: 0, width: side, height: side, fileId: "photo" }))]
const COVERED_AREA = drawingWork(covering(SQUARE.width), new Map(), NO_FILE, DRAWING_LIMITS.pixels).area
const COVERED_SCALE = pictureScale(COVERED_AREA.width, COVERED_AREA.height, DRAWING_LIMITS.pixels)
const coveredPixels = (side: number) => side * side * COVERED_SCALE * COVERED_SCALE

test("an image is priced for each pixel of the picture it covers, which the PNG holds", () => {
  const { coverPixel, imageCoverPixel } = DRAWING_COSTS
  expect(sceneWork(covering(SQUARE.width / 2)) - sceneWork(covering(SQUARE.width / 4))).toBeCloseTo((coveredPixels(SQUARE.width / 2) - coveredPixels(SQUARE.width / 4)) * (coverPixel + imageCoverPixel), 6)
})

test("images that cover the picture many times over are priced for its pixels once", () => {
  const drawn = DRAWING_COSTS.element.image + coveredPixels(SQUARE.width) * DRAWING_COSTS.coverPixel
  expect(sceneWork(covering(SQUARE.width, 4)) - sceneWork(covering(SQUARE.width, 2))).toBeCloseTo(2 * drawn, 6)
})

/** Plain boxes that cost about half the work limit, and 8 MB of text and of spaces. */
const BOXES = Array.from({ length: 3_000 }, (_, index) => ({ id: `${index}`, type: "rectangle", x: index * 20, y: 0, width: 10, height: 10 }))
const FILLER = `data:image/png;base64,${"A".repeat(8_000_000)}`
const SPACES = " ".repeat(8_000_000)
const BOXES_FILE = JSON.stringify({ type: "excalidraw", version: 2, elements: BOXES })
/** The spaces that follow each comma and colon of the boxes' file to make it 8 MB longer. */
const INDENT = " ".repeat(Math.ceil(SPACES.length / BOXES_FILE.split(/[,:]/).length))
/** Text that keeps the boxes within the work limit, but not a picture framed on a few of them, which
 * draws each larger. */
const FRAMED_FILLER = "x".repeat(6_000_000)

test.each([
  ["opens when an image's data URL holds it, which parses at little cost", { files: { unused: { id: "unused", mimeType: "image/png", dataURL: FILLER } } }, null],
  ["is too complex when a field the gate ignores holds it", { unused: FILLER }, `${TOO_COMPLEX} file size`],
  ["is too complex when spaces inside a string hold it", { unused: SPACES }, `${TOO_COMPLEX} file size`]
])("a drawing 8 MB longer %s", (_, fields, refused) => {
  expect(refusal(BOXES, fields)).toBe(refused)
})

test.each([
  ["between its tokens", BOXES_FILE.replace(/[,:]/g, (mark) => `${mark}${INDENT}`)],
  ["in one run after it", `${BOXES_FILE}${SPACES}`]
])("a drawing 8 MB longer opens when whitespace %s holds it, which parses at a price of its own", (_, text) => {
  expect(text.length - BOXES_FILE.length).toBeGreaterThanOrEqual(SPACES.length)
  expect(textRefusal(text)).toBeNull()
})

test("a picture framed on part of a drawing is still priced for reading the whole file", () => {
  const text = JSON.stringify({ type: "excalidraw", version: 2, elements: BOXES, unused: FRAMED_FILLER })
  const opened = openDrawing(text, text.length)
  if ("refused" in opened) throw new Error(opened.refused)
  expect(overBudget(opened.scene, DRAWING_LIMITS.pixels, { x: 0, y: 0, width: 1000, height: 1000 })).toBe(`${TOO_COMPLEX} file size`)
})

test.each([
  ["a deleted element", { ...SQUARE, id: "gone", isDeleted: true }],
  ["an element of no size", { ...SQUARE, id: "dot", width: 0, height: 0 }],
  ["an empty text", { id: "empty", type: "text", x: 0, y: 0, width: 10, height: 10, text: "" }]
])("%s, which a picture does not draw, is priced once for restore", (_, element) => {
  expect(sceneWork([SQUARE, element]) - sceneWork([SQUARE])).toBeCloseTo(DRAWING_COSTS.undrawn, 6)
})

test("a deleted path is priced for each point restore copies", () => {
  const deleted = (points: number[][]) => ({ id: "line", type: "line", x: 0, y: 0, points, isDeleted: true })
  const copies = sceneWork([SQUARE, deleted(ZIGZAG)]) - sceneWork([SQUARE, deleted(ZIGZAG.slice(0, 2))])
  expect(copies).toBeCloseTo((ZIGZAG.length - 2) * DRAWING_COSTS.restorePoint, 6)
})

/** A spiral of `count` points out from the origin, turning 30 degrees a point, which the pin's Douglas-Peucker
 * splits a few points at a time, then back to the origin when `closed`. */
function spiral(count: number, closed: boolean): number[][] {
  const turns = Array.from({ length: count - 2 }, (_, index) => {
    const [radius, angle] = [1 + (index + 1) * 0.01, ((index + 1) * Math.PI) / 6]
    return [radius * Math.cos(angle), radius * Math.sin(angle)]
  })
  return [[0, 0], ...turns, closed ? [0, 0] : [100, 100]]
}
const circle = (count: number) => Array.from({ length: count }, (_, index) => [50 * Math.cos((2 * Math.PI * index) / (count - 1)), 50 * Math.sin((2 * Math.PI * index) / (count - 1))])
const stroke = (points: number[][], backgroundColor = "transparent") => [{ id: "stroke", type: "freedraw", x: 0, y: 0, points, backgroundColor }]

test.each([
  ["a spiral of 10,000 points that ends where it starts", stroke(spiral(10_000, true)), `${TOO_COMPLEX} points`],
  ["the same spiral with a background", stroke(spiral(10_000, true), "#a5d8ff"), `${TOO_COMPLEX} overlapping fills`],
  ["the same spiral left open", stroke(spiral(10_000, false)), null],
  ["a hand-drawn circle of 1,000 points", stroke(circle(1_000)), null]
])("a freehand stroke whose ends meet is priced for the simplify pass of its fill curve: %s", (_, elements, refused) => {
  expect(refusal(elements)).toBe(refused)
})

/** A spiral of `count` points from the origin and back, out by `growth` and turning `turn` degrees a point, which
 * crosses itself on most rows of pixels it spans. */
function loopSpiral(count: number, turn: number, growth: number): number[][] {
  const turns = Array.from({ length: count - 2 }, (_, index) => {
    const [radius, angle] = [10 + (index + 1) * growth, ((index + 1) * turn * Math.PI) / 180]
    return [radius * Math.cos(angle), radius * Math.sin(angle)]
  })
  return [[0, 0], ...turns, [0, 0]]
}
/** A hand-drawn circle of `count` points around `radius`, a little wobbly. */
const blob = (count: number, radius: number) => Array.from({ length: count }, (_, index) => {
  const angle = (2 * Math.PI * index) / (count - 1)
  const wobble = radius * (1 + 0.05 * Math.sin(3 * angle))
  return [wobble * Math.cos(angle), wobble * Math.sin(angle)]
})
const filledLoop = (points: number[][], fillStyle: string, fields: object = {}) => [{ id: "loop", type: "freedraw", x: 0, y: 0, points, backgroundColor: "#a5d8ff", fillStyle, roughness: 0, strokeWidth: 1, ...fields }]
const ROUNDNESS = { roundness: { type: 2 } }
/** The spellings older files use for a rounded or sharp element in place of `roundness`. */
const LEGACY_ROUND = { strokeSharpness: "round" }
const LEGACY_SHARP = { strokeSharpness: "sharp" }
const ROUND_LINE = { type: "line", ...ROUNDNESS }
const SHARP_LINE = { type: "line" }

test.each([
  ["a self-crossing spiral of 4,000 points with a solid fill", filledLoop(loopSpiral(4_000, 89, 0.1), "solid"), `${TOO_COMPLEX} overlapping fills`],
  ["the same spiral with no background", filledLoop(loopSpiral(4_000, 89, 0.1), "solid", { backgroundColor: "transparent" }), null],
  ["the same spiral with a hachure fill", filledLoop(loopSpiral(4_000, 89, 0.1), "hachure"), `${TOO_COMPLEX} fill patterns`],
  ["a rounded line's spiral of 1,000 points with a hachure fill", filledLoop(loopSpiral(1_000, 120, 0.5), "hachure", ROUND_LINE), `${TOO_COMPLEX} fill patterns`],
  ["a sharp line's spiral of 1,000 points with a hachure fill", filledLoop(loopSpiral(1_000, 120, 0.5), "hachure", SHARP_LINE), `${TOO_COMPLEX} fill patterns`],
  ["a hand-drawn circle of 300 points with a solid fill", filledLoop(blob(300, 200), "solid"), null],
  ["a hand-drawn circle of 300 points with a hachure fill", filledLoop(blob(300, 200), "hachure"), null],
  ["a hand-drawn circle of 2,000 points with a solid fill", filledLoop(blob(2_000, 600), "solid"), null],
])("a curve whose ends meet is priced for the fill the renderer draws through its points: %s", (_, elements, refused) => {
  expect(refusal(elements)).toBe(refused)
})

test("a line's solid fill is priced as a freehand stroke's is, sharp or rounded", () => {
  const star = loopSpiral(1_000, 179, 0.4)
  const fill = (fields: object) => sceneWork(filledLoop(star, "solid", fields)) - sceneWork(filledLoop(star, "solid", { ...fields, backgroundColor: "transparent" }))
  expect(fill(ROUND_LINE)).toBeCloseTo(fill({}), 3)
  expect(fill(SHARP_LINE)).toBe(fill(ROUND_LINE))
})

test("a line's fill pattern is priced for the samples of the curve the pin may draw through it, sharp or rounded", () => {
  const work = (fields: object) => sceneWork(filledLoop(blob(300, 200), "hachure", { type: "line", ...fields }))
  expect(work(ROUND_LINE)).toBe(work({}))
  expect(work({ strokeSharpness: "round" })).toBe(work(ROUND_LINE))
  expect(work({ ...ROUND_LINE, elbowed: true })).toBe(work(ROUND_LINE))
})

const turningPath = (fields: object) => filledLoop(loopSpiral(1_000, 120, 0.5), "solid", { type: "line", backgroundColor: "transparent", ...fields })

test.each([
  ["a rounded line", turningPath(ROUND_LINE)],
  ["a rounded arrow", turningPath({ ...ROUNDNESS, type: "arrow" })],
  ["a line rounded by the legacy strokeSharpness", turningPath({ strokeSharpness: "round" })],
  ["a sharp line", turningPath(SHARP_LINE)],
])("a path of 1,000 points turning 120 degrees a point is priced for the curve the pin may draw through them: %s", (_, elements) => {
  expect(refusal(elements)).toBe(`${TOO_COMPLEX} points`)
})

test("an arrow is priced alike sharp or rounded, and elbowed for the distances simplify measures on 10 samples a point as well", () => {
  const squareLaps = Array.from({ length: 400 }, (_, index) => [[0, 0], [400, 0], [400, 400], [0, 400]][index % 4])
  const arrow = (fields: object) => sceneWork([{ id: "arrow", type: "arrow", x: 0, y: 0, points: squareLaps, ...fields }])
  const samples = 10 * squareLaps.length
  expect(arrow({ elbowed: true }) - arrow({})).toBeCloseTo(((samples * (samples - 1)) / 2) * DRAWING_COSTS.simplifyTest, 6)
  expect(arrow({ ...ROUNDNESS, elbowed: true })).toBe(arrow({ elbowed: true }))
  expect(arrow(ROUNDNESS)).toBe(arrow({}))
})

/** A random walk of `count` points `step` apart within a square `side` wide, out to its corners and
 * back to where it starts, so its ends meet. */
function scribble(count: number, step: number, side: number): number[][] {
  let seed = 12_345
  const random = () => (seed = (Math.imul(seed, 1_664_525) + 1_013_904_223) >>> 0) / 2 ** 32
  const walk = [[0, 0], [side / 2, side / 2], [-side / 2, -side / 2], [0, 0]]
  while (walk.length < count - 1) {
    const [[x, y], angle] = [walk[walk.length - 1], random() * 2 * Math.PI]
    walk.push([Math.min(side / 2, Math.max(-side / 2, x + step * Math.cos(angle))), Math.min(side / 2, Math.max(-side / 2, y + step * Math.sin(angle)))])
  }
  return [...walk, [0, 0]]
}
const SCRIBBLE = scribble(10_000, 0.1, 60)
/** A scribble of steps a twentieth of a unit within a square 2 units wide. */
const TINY_SCRIBBLE = scribble(10_000, 0.05, 2)
/** Ten thousand points in one place. */
const DOT = Array.from({ length: 10_000 }, () => [0, 0])
/** A right-angled walk of `count` points one unit apart within a square 60 units wide. */
const staircase = (count: number) => Array.from({ length: count }, (_, index) => [Math.ceil(index / 2) % 60, Math.floor(index / 2) % 60])
/** How far rough.js may move each point at roughness 10 on each axis: by 60 and 73.6 on the outline's
 * two strokes, and by 34.128 on a solid fill, which draws at 10.8. */
const STROKE_OFFSET_AT_10 = 133.6
const FILL_OFFSET_AT_10 = 34.128
const DEFAULT_STROKE_OFFSET = 5.206
const rough = (roughness: number | undefined, fields: object = {}) => filledLoop(SCRIBBLE, "solid", { ...ROUND_LINE, roughness, ...fields })
const plain = (fields: object) => [{ id: "path", type: "line", x: 0, y: 0, strokeWidth: 1, roughness: 0, ...fields }]

test.each([
  ["a rounded line at roughness 10 with a solid fill", rough(10), `${TOO_COMPLEX} outlines`],
  ["the same line at roughness 6", rough(6), `${TOO_COMPLEX} outlines`],
  ["a rounded arrow at roughness 10", rough(10, { type: "arrow", backgroundColor: "transparent" }), `${TOO_COMPLEX} outlines`],
  ["a sharp line at roughness 10", rough(10, { roundness: null }), `${TOO_COMPLEX} outlines`],
  ["the same line at roughness 0", rough(0), null],
  ["a sharp line of tiny steps with a solid fill at roughness 2", plain({ points: TINY_SCRIBBLE, roughness: 2, backgroundColor: "#a5d8ff", fillStyle: "solid" }), `${TOO_COMPLEX} outlines`],
  ["the same line at roughness 0", plain({ points: TINY_SCRIBBLE, backgroundColor: "#a5d8ff", fillStyle: "solid" }), null],
  ["an elbow arrow of tiny steps at roughness 10", plain({ type: "arrow", elbowed: true, points: staircase(10_000), roughness: 10 }), `${TOO_COMPLEX} outlines`],
  ["a rounded line whose points all sit in one place, at roughness 2.5", plain({ points: DOT, ...ROUNDNESS, roughness: 2.5 }), `${TOO_COMPLEX} outlines`],
  ["the same line at roughness 1", plain({ points: DOT, ...ROUNDNESS, roughness: 1 }), null],
])("a path through points a fraction of a pixel apart is priced for the swings rough.js draws at each: %s", (_, elements, refused) => {
  expect(refusal(elements)).toBe(refused)
})

test.each([
  ["a sharp line 4 wide", plain({ points: TINY_SCRIBBLE, strokeWidth: 4 }), `${TOO_COMPLEX} outlines`],
  ["a sharp arrow 100 wide", plain({ type: "arrow", points: TINY_SCRIBBLE, strokeWidth: 100 }), `${TOO_COMPLEX} outlines`],
  ["a rounded line 100 wide whose points all sit in one place", plain({ points: DOT, ...ROUNDNESS, strokeWidth: 100 }), `${TOO_COMPLEX} outlines`],
  ["a sharp line 1 wide", plain({ points: TINY_SCRIBBLE }), null],
])("a path of 10,000 points is priced per point for its stroke's width, however short its steps: %s", (_, elements, refused) => {
  expect(refusal(elements)).toBe(refused)
})

const pathWork = (elements: Record<string, unknown>[]) => drawingWork(elements, new Map(), NO_FILE, DRAWING_LIMITS.pixels)
const scaleOf = (elements: Record<string, unknown>[]) => {
  const { area } = pathWork(elements)
  return pictureScale(area.width, area.height, DRAWING_LIMITS.pixels)
}
/** How far either side of a cutoff a test's stroke widths sit, as a share of it. */
const EDGE_STEP = 1e-9

test.each([
  ["a sharp line", {}],
  ["a rounded line", ROUNDNESS],
  ["an elbow arrow", { type: "arrow", elbowed: true }],
  ["a line whose points all sit in one place", { points: DOT.slice(0, 100) }],
])("a path is priced per point for its stroke's width and how far rough.js moves it, at the picture's scale: %s", (_, fields) => {
  const path = (more: object) => plain({ points: SCRIBBLE.slice(0, 100), ...fields, ...more })
  const scale = scaleOf(path({}))
  const points = ((path({})[0] as Record<string, unknown>).points as unknown[]).length
  const work = (more: object) => pathWork(path(more)).total
  expect(work({ roughness: 10 }) - work({})).toBeCloseTo(points * STROKE_OFFSET_AT_10 * scale * DRAWING_COSTS.roughOffset, 6)
  expect(work({ roughness: undefined }) - work({})).toBeCloseTo(points * DEFAULT_STROKE_OFFSET * scale * DRAWING_COSTS.roughOffset, 6)
  if (work({ strokeWidth: 0.5 }) === work({ strokeWidth: 0.25 })) throw new Error("a stroke under a pixel wide covers a pixel")
  expect(work({ strokeWidth: 0.5 }) - work({ strokeWidth: 0.25 })).toBeGreaterThanOrEqual(points * 0.25 * scale * DRAWING_COSTS.strokePoint - 1e-6)
})

test.each([
  ["a rounded line", ROUND_LINE, STROKE_OFFSET_AT_10 + FILL_OFFSET_AT_10],
  ["a sharp line", SHARP_LINE, STROKE_OFFSET_AT_10 + FILL_OFFSET_AT_10],
  ["a freehand stroke, whose outline rough.js never draws", {}, FILL_OFFSET_AT_10],
  ["a rounded line with a hachure fill, which rough.js samples from the curve it does not move", { ...ROUND_LINE, fillStyle: "hachure" }, STROKE_OFFSET_AT_10],
])("a path's solid fill draws rougher still: %s", (_, fields, offset) => {
  const work = (roughness: number) => pathWork(filledLoop(SCRIBBLE, "solid", { ...fields, roughness }))
  const perOffset = SCRIBBLE.length * scaleOf(filledLoop(SCRIBBLE, "solid", fields)) * DRAWING_COSTS.roughOffset
  expect((work(10).total - work(0).total) / perOffset).toBeCloseTo(offset, 3)
})

const shape = (type: string, fields: object = {}) => ({ id: "shape", type, x: 0, y: 0, width: 60, height: 60, strokeWidth: 1, roughness: 0, ...fields })

test.each([
  ["a rectangle", shape("rectangle"), STROKE_OFFSET_AT_10],
  ["a rounded rectangle", shape("rectangle", { roundness: { type: 3 } }), STROKE_OFFSET_AT_10],
  ["a diamond", shape("diamond"), STROKE_OFFSET_AT_10],
  ["an ellipse", shape("ellipse"), STROKE_OFFSET_AT_10],
  ["an embed, priced as filled whatever its background", shape("embeddable"), STROKE_OFFSET_AT_10 + FILL_OFFSET_AT_10],
])("a shape is priced as a path of one point: %s", (_, element, transparentOffset) => {
  const scale = scaleOf([element])
  const work = (fields: object) => pathWork([{ ...element, ...fields }]).total
  expect(work({ roughness: 10 }) - work({})).toBeCloseTo(transparentOffset * scale * DRAWING_COSTS.roughOffset, 6)
  expect(work({ roughness: 10, backgroundColor: "#a5d8ff" }) - work({ backgroundColor: "#a5d8ff" })).toBeCloseTo((STROKE_OFFSET_AT_10 + FILL_OFFSET_AT_10) * scale * DRAWING_COSTS.roughOffset, 6)
})

test.each([
  ["an iframe", "iframe", {}],
  ["an embed whose stroke is transparent", "embeddable", { strokeColor: "transparent" }],
])("%s is priced for the fill the export paints on its transparent background", (_, type, fields) => {
  const work = (backgroundColor: string) => pathWork([shape(type, { fillStyle: "cross-hatch", roughness: 1, backgroundColor, ...fields })]).total
  expect(work(TRANSPARENT)).toBe(work("#f4f4f6"))
})

test.each([
  ["100 wide, 2 pixels at the picture's scale", 100, `${TOO_COMPLEX} outlines`],
  ["1 wide, a fiftieth of a pixel", 1, null],
])("1,206 ellipses 99,000 wide stacked in one place are priced for the points rough.js samples on each when the stroke is a pixel wide or more: %s", (_, strokeWidth, refused) => {
  const ellipses = Array.from({ length: 1_206 }, (_, index) => shape("ellipse", { id: `${index}`, width: 99_000, height: 99_000, strokeWidth, roughness: 10 }))
  expect(refusal(ellipses)).toBe(refused)
})

test.each([
  ["solid", 0],
  ["dashed", 0.5],
  ["dotted", 0.5],
])("an ellipse is priced for its sampled points once its %s stroke, as wide as the pin draws it, may be a pixel wide at the scale the export may draw at", (strokeStyle, widening) => {
  const ellipse = (strokeWidth: number) => [shape("ellipse", { width: 99_000, height: 99_000, strokeStyle, strokeWidth })]
  const edge = 1 / (scaleOf(ellipse(1)) * DRAWING_LIMITS.scaleSlack) - widening
  const work = (strokeWidth: number) => sceneWork(ellipse(strokeWidth))
  const sampled = 4 * (10 + 0.95 * Math.sqrt(Math.sqrt(2 * 99_000 * 99_000))) * DRAWING_COSTS.ellipsePoint
  expect(work(edge * (1 + EDGE_STEP)) - work(edge * (1 - EDGE_STEP))).toBeCloseTo(sampled, 3)
  expect(work(edge * (1 - EDGE_STEP)) - work(edge * (1 - 2 * EDGE_STEP))).toBeCloseTo(0, 3)
  expect(work(edge * (1 + 2 * EDGE_STEP)) - work(edge * (1 + EDGE_STEP))).toBeCloseTo(0, 3)
})

test("an ellipse's sampled points are priced for the stroke that reaches a pixel at the bound the renderer rounds as `priced * scaleSlack`, not one bit later", () => {
  const strokeWidth = 0.5465346534653465
  const side = 1_084
  const ellipse = (width: number) => [shape("ellipse", { width: side, height: side, strokeWidth: width })]
  const scale = scaleOf(ellipse(strokeWidth))
  expect(strokeWidth * (scale * DRAWING_LIMITS.scaleSlack)).toBe(1)
  expect(strokeWidth * scale * DRAWING_LIMITS.scaleSlack).toBeLessThan(1)
  const sampled = 4 * (10 + 0.95 * Math.sqrt(Math.sqrt(2 * side * side))) * DRAWING_COSTS.ellipsePoint
  expect(sceneWork(ellipse(strokeWidth)) - sceneWork(ellipse(strokeWidth * (1 - EDGE_STEP)))).toBeCloseTo(sampled, 3)
})

test.each([
  ["a thin stroke at roughness 0", { strokeWidth: 1, roughness: 0 }],
  ["a thin stroke at roughness 1", { strokeWidth: 1, roughness: 1 }],
  ["a stroke a pixel wide and more", { strokeWidth: 100, roughness: 0 }],
])("an ellipse's solid fill is priced for the points rough.js samples again for it, and a pattern's is not, with %s", (_, fields) => {
  const fill = (type: string, fillStyle: string) => {
    const work = (backgroundColor: string) => sceneWork([shape(type, { width: 99_000, height: 99_000, fillStyle, backgroundColor, ...fields })])
    return work("#a5d8ff") - work(TRANSPARENT)
  }
  const sampled = 4 * (10 + 0.95 * Math.sqrt(Math.sqrt(2 * 99_000 * 99_000))) * DRAWING_COSTS.ellipseFillPoint
  expect(fill("ellipse", "solid") - fill("rectangle", "solid")).toBeCloseTo(sampled, 6)
  expect(fill("ellipse", "hachure") - fill("rectangle", "hachure")).toBeCloseTo(0, 6)
})

test.each([
  ["a solid fill", "#a5d8ff", `${TOO_COMPLEX} overlapping fills`],
  ["no fill", TRANSPARENT, null],
])("400 ellipses 99,000 wide stacked in one place, with a stroke under a pixel, are priced for the points rough.js samples for a solid fill: %s", (_, backgroundColor, refused) => {
  const ellipses = Array.from({ length: 400 }, (_, index) => shape("ellipse", { id: `${index}`, width: 99_000, height: 99_000, backgroundColor }))
  expect(refusal(ellipses)).toBe(refused)
})

test.each([
  ["an elbow arrow", { elbowed: true }, `${TOO_COMPLEX} outlines`],
  ["a sharp arrow", {}, null],
])("2,400 arrows from (0, 0) to (32, 0) to (32, 32) are priced for the distances simplify measures on the points rough.js's path samples, fill or not: %s", (_, fields, refused) => {
  const arrows = Array.from({ length: 2_400 }, (_, index) => ({ id: `${index}`, type: "arrow", x: 0, y: 0, points: [[0, 0], [32, 0], [32, 32]], ...fields }))
  expect(refusal(arrows)).toBe(refused)
})

test.each([
  ["rounded rectangles", "rectangle", ROUNDNESS, `${TOO_COMPLEX} outlines`],
  ["rounded diamonds", "diamond", ROUNDNESS, `${TOO_COMPLEX} outlines`],
  ["rectangles an older file rounds", "rectangle", LEGACY_ROUND, `${TOO_COMPLEX} outlines`],
  ["diamonds an older file rounds", "diamond", { ...LEGACY_ROUND, roundness: null }, `${TOO_COMPLEX} outlines`],
  ["sharp rectangles", "rectangle", {}, null],
  ["sharp diamonds", "diamond", {}, null],
  ["rectangles an older file keeps sharp", "rectangle", LEGACY_SHARP, null],
])("400 %s 99,000 wide stacked in one place are priced for the distances simplify measures on the points rough.js's path samples on each", (_, type, fields, refused) => {
  const shapes = Array.from({ length: 400 }, (_, index) => shape(type, { id: `${index}`, width: 99_000, height: 99_000, ...fields }))
  expect(refusal(shapes)).toBe(refused)
})

test.each([
  ["a rectangle", "rectangle"],
  ["a diamond", "diamond"],
  ["an iframe", "iframe"],
  ["an embed", "embeddable"],
])("%s an older file rounds with strokeSharpness is priced as one with a roundness", (_, type) => {
  const work = (fields: object) => sceneWork([shape(type, { width: 500, height: 300, ...fields })])
  const rounded = work(ROUNDNESS)
  expect(rounded).toBeGreaterThan(work({}))
  for (const legacy of [LEGACY_ROUND, { ...LEGACY_ROUND, roundness: null }, { ...LEGACY_ROUND, roundness: false }]) expect(work(legacy)).toBe(rounded)
  expect(work({ ...ROUNDNESS, ...LEGACY_SHARP })).toBe(rounded)
  expect(work(LEGACY_SHARP)).toBe(work({}))
})

test.each([
  ["with a background", "#fff3bf"],
  ["with a transparent background", TRANSPARENT],
])("100 sticky notes 2,000 wide stacked in one place are priced for the passes the pin makes over each one's area: %s", (_, backgroundColor) => {
  const notes = Array.from({ length: 100 }, (_, index) => shape("stickynote", { id: `${index}`, width: 2_000, height: 2_000, roughness: 1, backgroundColor }))
  expect(refusal(notes)).toBe(`${TOO_COMPLEX} overlapping fills`)
  expect(refusal(notes.slice(0, 10))).toBeNull()
})

test.each([
  ["at roughness 10", { roughness: 10 }, `${TOO_COMPLEX} outlines`],
  ["100 wide", { strokeWidth: 100 }, `${TOO_COMPLEX} outlines`],
  ["at roughness 0", {}, null],
])("2,963 rounded rectangles stacked in one place are priced for each one's point: %s", (_, fields, refused) => {
  const rectangles = Array.from({ length: 2_963 }, (_, index) => shape("rectangle", { id: `${index}`, roundness: { type: 3 }, backgroundColor: "#a5d8ff", fillStyle: "solid", ...fields }))
  expect(refusal(rectangles)).toBe(refused)
})

/** A diagram of `boxes` labelled rounded boxes, 20 to a row, each joined to the next by a curved
 * arrow or, every other box, by an elbow arrow below them. */
function diagram(boxes: number): unknown[] {
  const ordinary = { strokeWidth: 2, roughness: 1, strokeColor: "#1e1e1e", backgroundColor: "transparent", fillStyle: "solid" }
  return Array.from({ length: boxes }, (_, index) => {
    const [x, y] = [(index % 20) * 300, Math.floor(index / 20) * 200]
    const box = { ...ordinary, id: `b${index}`, type: "rectangle", x, y, width: 200, height: 100, roundness: { type: 3 }, boundElements: [{ type: "text", id: `t${index}` }] }
    const label = { ...ordinary, id: `t${index}`, type: "text", x: x + 20, y: y + 37, width: 160, height: 25, text: `Step ${index}`, originalText: `Step ${index}`, fontSize: 20, fontFamily: 5, containerId: `b${index}`, lineHeight: 1.25 }
    if (index % 20 === 19) return [box, label]
    const curved = { ...ordinary, id: `c${index}`, type: "arrow", x: x + 200, y: y + 30, width: 100, height: 30, roundness: { type: 2 }, points: [[0, 0], [50, 30], [100, 0]], endArrowhead: "arrow" }
    const elbow = { ...ordinary, id: `e${index}`, type: "arrow", x: x + 100, y: y + 100, width: 300, height: 40, elbowed: true, points: [[0, 0], [0, 40], [300, 40], [300, 0]], endArrowhead: "arrow" }
    return [box, label, index % 2 ? elbow : curved]
  }).flat()
}

test.each([300, 1_500])("a diagram of %d boxes joined by curved and elbow arrows opens", (boxes) => {
  expect(refusal(diagram(boxes))).toBeNull()
})

test("each element, deleted ones included, is priced for each character of the longest fractional index", () => {
  const LONGEST = "a0".padEnd(50, "V")
  const indexed = (index: string | null) => sceneWork([{ ...SQUARE, index: "a0" }, { ...SQUARE, id: "gone", isDeleted: true, index }])
  expect(indexed(LONGEST) - indexed(null)).toBeCloseTo(2 * (LONGEST.length - 2) * DRAWING_COSTS.indexCharacter, 6)
})

test.each([
  ["drawn", false],
  ["deleted", true]
])("arrows of the old binding schema are priced at the points of what they name, %s or not", (_, isDeleted) => {
  const line = { id: "line", type: "line", x: 0, y: 0, points: ZIGZAG, ...THIN, isDeleted }
  const arrows = Array.from({ length: 30 }, (_, index) => ({ id: `${index}`, type: "arrow", x: 0, y: 0, points: [[0, 0], [100, 100]], startBinding: LEGACY_BINDING, endBinding: LEGACY_BINDING, isDeleted }))
  expect(refusal([line, ...arrows])).toBe(`${TOO_COMPLEX} arrow bindings`)
})

test.each([
  ["a live arrow's for an editor's restore and the picture's two", false, 3],
  ["a deleted arrow's for an editor's restore alone", true, 1]
])("each binding of the old schema is priced for each restore that rewrites it, %s", (_, isDeleted, restores) => {
  const line = { id: "line", type: "line", x: 0, y: 0, points: ZIGZAG, ...THIN }
  const arrow = (binding: object) => ({ id: "arrow", type: "arrow", x: 0, y: 0, points: [[0, 0], [100, 100]], startBinding: binding, endBinding: binding, isDeleted })
  const rewrite = DRAWING_COSTS.bindingRepair + ZIGZAG.length * DRAWING_COSTS.bindingPoint
  expect(sceneWork([line, arrow(LEGACY_BINDING)]) - sceneWork([line, arrow({ ...LEGACY_BINDING, mode: "orbit" })])).toBeCloseTo(2 * restores * rewrite, 3)
})
