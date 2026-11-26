import type { ExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import { expect, test } from "bun:test"

import type { Frame } from "@/drawing/work"
import { shownArea } from "./drawing-area"

const BASE = { angle: 0, frameId: null, strokeWidth: 2, fontSize: 20, endArrowhead: null, containerId: null, name: null }
const FRAME = { ...BASE, id: "frame", type: "frame", x: 0, y: 0, width: 200, height: 200 }
const IN_FRAME = { frameId: FRAME.id }
const BOX = { ...BASE, id: "box", type: "rectangle", x: 50, y: 50, width: 100, height: 100 }
const ARROW = { ...BASE, id: "arrow", type: "arrow", x: 100, y: 100, width: 300, height: 0 }
/** The frame's box, its margin, and above it its one line of name and its margin. */
const FRAME_AREA = { x: -10, y: -30.5, width: 220, height: 240.5 }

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
