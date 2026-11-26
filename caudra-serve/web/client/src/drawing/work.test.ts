import { expect, test } from "bun:test"

import { DRAWING_LIMITS } from "./limits"
import { openDrawing, overBudget, TOO_COMPLEX } from "./scene"
import { drawingWork, pictureScale } from "./work"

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
const ZIGZAG = Array.from({ length: 9_999 }, (_, index) => [index * 5, (index % 2) * 50])
const LEGACY_BINDING = { elementId: "line", focus: 0, gap: 1 }

function refusal(elements: unknown[]): string | null {
  const text = JSON.stringify({ type: "excalidraw", version: 2, elements })
  const opened = openDrawing(text, text.length)
  return "refused" in opened ? opened.refused : null
}

test("text is priced at the size it draws at, whatever its box", () => {
  const glyphs = Array.from({ length: 10_000 }, (_, index) => ({ id: `${index}`, type: "text", x: 0, y: 0, width: 1, height: 1, text: "W", fontSize: 2_000, lineHeight: 1.25 }))
  expect(refusal(glyphs)).toBe(`${TOO_COMPLEX} text`)
})

test("a picture is priced on the area the export frames, which leaves out what a drawn frame clips", () => {
  const children = Array.from({ length: 160 }, (_, index) => ({ ...SQUARE, id: `${index}`, frameId: "frame" }))
  const far = { ...SQUARE, id: "far", x: 99_000, y: 99_000, width: 10, height: 10, fillStyle: "solid", frameId: "frame" }
  expect(drawingWork([FRAME, ...children, far], new Map(), DRAWING_LIMITS.pixels).area).toEqual({ x: -10, y: -10, width: 1020, height: 1020 })
  expect(refusal([FRAME, ...children, far])).toBe(`${TOO_COMPLEX} fill patterns`)
})

test("a text another element lists as its label is priced each time a picture draws it", () => {
  const label = { id: "label", type: "text", x: 0, y: 0, width: 100, height: 25, text: "W".repeat(100), fontSize: 20 }
  const box = { ...SQUARE, fillStyle: "solid" }
  const work = (elements: unknown[]) => drawingWork(elements as Record<string, unknown>[], new Map(), DRAWING_LIMITS.pixels).total
  const once = work([box, label])
  expect(work([{ ...box, boundElements: [{ type: "text", id: "label" }] }, label]) - once).toBeCloseTo(once - work([box]))
})

test("a picture whose estimate is no number is too complex, never within the limit", () => {
  const text = JSON.stringify({ type: "excalidraw", version: 2, elements: [SQUARE] })
  const opened = openDrawing(text, text.length)
  if ("refused" in opened) throw new Error(opened.refused)
  expect(overBudget(opened.scene, DRAWING_LIMITS.pixels, { x: 0, y: 0, width: Number.NaN, height: 1 })).toStartWith(TOO_COMPLEX)
})

test.each([
  ["drawn", false],
  ["deleted", true]
])("arrows of the old binding schema are priced at the points of what they name, %s or not", (_, isDeleted) => {
  const line = { id: "line", type: "line", x: 0, y: 0, points: ZIGZAG, isDeleted }
  const arrows = Array.from({ length: 30 }, (_, index) => ({ id: `${index}`, type: "arrow", x: 0, y: 0, points: [[0, 0], [100, 100]], startBinding: LEGACY_BINDING, endBinding: LEGACY_BINDING, isDeleted }))
  expect(refusal([line, ...arrows])).toBe(`${TOO_COMPLEX} arrow bindings`)
})
