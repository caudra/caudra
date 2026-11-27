import type { ExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import { expect, test } from "bun:test"

import type { Frame } from "@/drawing/work"
import { cutFrameNames, shownArea } from "./drawing-area"

const BASE = { angle: 0, frameId: null, strokeWidth: 2, roughness: 1, backgroundColor: "transparent", fillStyle: "solid", fontSize: 20, startArrowhead: null, endArrowhead: null, containerId: null, name: null }
const FRAME = { ...BASE, id: "frame", type: "frame", x: 0, y: 0, width: 200, height: 200 }
const IN_FRAME = { frameId: FRAME.id }
const BOX = { ...BASE, id: "box", type: "rectangle", x: 50, y: 50, width: 100, height: 100 }
const ARROW = { ...BASE, id: "arrow", type: "arrow", x: 100, y: 100, width: 300, height: 0 }
/** The frame's box, its margin, and above it its one line of name and its margin. */
const FRAME_AREA = { x: -10, y: -30.5, width: 220, height: 240.5 }
/** How wide the stand-in for the package measures each character of a text's longest line. */
const GLYPH_WIDTH = 8

/** The area `elements` show, each element bounded by its own box. */
function area(...elements: object[]): Frame {
  const bounds = (shown: readonly ExcalidrawElement[]) => {
    const [{ x, y, width, height }] = shown
    return [x, y, x + width, y + height] as [number, number, number, number]
  }
  return shownArea(elements as ExcalidrawElement[], bounds as Parameters<typeof shownArea>[1])
}

test.each([
  ["a box keeps the margin the editor's canvas of it keeps", [BOX], { x: 30, y: 30, width: 140, height: 140 }],
  ["a text keeps half its font size around its box, which its lines may pass", [{ ...BOX, type: "text", width: 1, height: 1, fontSize: 40 }], { x: 30, y: 30, width: 41, height: 41 }],
  ["an image keeps the export's own margin, as it draws nothing past its box", [{ ...BOX, type: "image" }], { x: 40, y: 40, width: 120, height: 120 }],
  ["a small text keeps the export's own margin", [{ ...BOX, type: "text", fontSize: 4 }], { x: 40, y: 40, width: 120, height: 120 }],
  ["an arrow with an end arrowhead keeps more", [{ ...ARROW, endArrowhead: "arrow" }], { x: 60, y: 60, width: 380, height: 80 }],
  ["a freehand stroke keeps twelve stroke widths", [{ ...BOX, type: "freedraw", strokeWidth: 4 }], { x: 2, y: 2, width: 196, height: 196 }],
  ["a stroke wider than the canvas's margin keeps half its width, dashed or not, and the edge of its ink", [{ ...BOX, strokeWidth: 80, roughness: 0 }], { x: 8.25, y: 8.25, width: 183.5, height: 183.5 }],
  ["a long rough box keeps how far each unit of roughness bends its lines", [{ ...BOX, width: 10_000, roughness: 2 }], { x: -73.156, y: -73.156, width: 10_246.311, height: 346.311 }],
  ["a zigzag fill keeps how far its pattern passes the box", [{ ...BOX, strokeWidth: 4, backgroundColor: "#a5d8ff", fillStyle: "zigzag" }], { x: 19.338, y: 19.338, width: 161.324, height: 161.324 }],
  ["a rough ellipse keeps how far it bulges where it starts", [{ ...BOX, type: "ellipse", width: 3000, height: 30_000, roughness: 0.01 }], { x: -304.665, y: -304.665, width: 3709.33, height: 30_709.33 }],
  ["a thin freehand stroke keeps its outline, past twelve stroke widths", [{ ...BOX, type: "freedraw", strokeWidth: 0.5 }], { x: 34.875, y: 34.875, width: 130.25, height: 130.25 }],
  ["an arrow with a start arrowhead keeps its arrowhead", [{ ...ARROW, startArrowhead: "triangle" }], { x: 65, y: 65, width: 370, height: 70 }],
  ["an elbow arrow keeps twice how far its roughness bends its line", [{ ...ARROW, elbowed: true, roughness: 2 }], { x: 69.126, y: 69.126, width: 361.748, height: 61.748 }],
  ["a filled line keeps how far its fill and its pattern stray", [{ ...BOX, type: "line", backgroundColor: "#a5d8ff", fillStyle: "hachure" }], { x: 26.154, y: 26.154, width: 147.692, height: 147.692 }],
  ["a filled freehand loop keeps how far the curve of its fill passes its points", [{ ...BOX, type: "freedraw", strokeWidth: 1, backgroundColor: "#a5d8ff" }], { x: 16.467, y: 16.467, width: 167.065, height: 167.065 }],
  ["a turned box holds its turned canvas", [{ ...BOX, angle: Math.PI / 2, width: 200, height: 20 }], { x: 120, y: -60, width: 60, height: 240 }],
  ["a frame holds its name and what it clips", [FRAME, { ...BOX, ...IN_FRAME, x: 150, width: 500 }], FRAME_AREA],
  ["a frame clips a label with its container", [FRAME, { ...BOX, ...IN_FRAME, x: 150, width: 500 }, { ...BOX, ...IN_FRAME, id: "label", type: "text", containerId: "box", x: 600 }], FRAME_AREA],
  ["a frame's name holds each of its lines", [{ ...FRAME, name: "one\ntwo\r\nthree" }], { ...FRAME_AREA, y: -65.5, height: 275.5 }],
  ["an arrow in a frame that leaves it shows whole", [FRAME, { ...ARROW, ...IN_FRAME }], { x: -10, y: -30.5, width: 430, height: 240.5 }],
  ["an arrow's label in a frame shows whole", [FRAME, { ...ARROW, ...IN_FRAME }, { ...BOX, ...IN_FRAME, id: "label", type: "text", containerId: "arrow", x: 600, y: 0, width: 10, height: 10 }], { x: -10, y: -30.5, width: 630, height: 240.5 }],
])("%s", (_, elements, expected) => {
  const shown = area(...elements)
  for (const [key, value] of Object.entries(expected)) expect(shown[key as keyof Frame]).toBeCloseTo(value)
})

/** Measures each text as `GLYPH_WIDTH` for each character of its longest line, as the package's
 * `convertToExcalidrawElements` measures one in its own font. */
const PACKAGE = {
  FONT_FAMILY: { Helvetica: 2 },
  convertToExcalidrawElements: (texts: readonly { text: string }[]) => texts.map(({ text }) => ({ width: Math.max(...text.split("\n").map((line) => line.length)) * GLYPH_WIDTH })),
} as unknown as Parameters<typeof cutFrameNames>[1]
const WIDE = "w".repeat(FRAME.width / GLYPH_WIDTH)

test.each([
  ["a name as wide as its frame is whole", [{ ...FRAME, name: WIDE }], 0],
  ["a name one character wider is cut", [{ ...FRAME, name: `${WIDE}w` }], 1],
  ["a frame of no name has the default one, cut when it is wider", [{ ...FRAME, width: GLYPH_WIDTH }], 1],
  ["an AI frame's default name is cut when it is wider", [{ ...FRAME, type: "magicframe", width: "AI Frame".length * GLYPH_WIDTH - 1 }], 1],
  ["an empty name has nothing to cut", [{ ...FRAME, width: 0, name: "" }], 0],
  ["a name whose lines each fit is whole, though they are wider on one line", [{ ...FRAME, name: `${WIDE}\n${WIDE}` }], 0],
  ["each frame counts once, and nothing else counts", [{ ...FRAME, name: `${WIDE}w` }, { ...FRAME, id: "other", name: `${WIDE}ww` }, { ...BOX, type: "text", text: `${WIDE}w` }], 2],
])("%s", (_, elements, cut) => {
  expect(cutFrameNames(elements as unknown as ExcalidrawElement[], PACKAGE)).toBe(cut)
})
