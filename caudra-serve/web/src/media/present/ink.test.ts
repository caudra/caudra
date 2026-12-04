import { expect, test } from "bun:test"

import { openDrawing } from "@/drawing/scene"
import { slidesOf, stepOf } from "@/drawing/slides"
import { isFields, type Fields } from "@/drawing/restore"
import { FRAME_GONE } from "../drawing-words"
import { cleared, EMPTY_PAGE, erased, ERASER_RADIUS, eraserSteps, fileWithInk, forgotten, freedrawOf, INK_WIDTH, isStroke, MAX_PAGE_STROKES, MAX_STROKE_POINTS, MAX_TALK_POINTS, redone, strokePath, takesPoint, talkInkFits, touches, undone, withStroke, type InkPage, type Stroke } from "./ink"

const WIDE = 2
const NOW = 1_700_000_000_000
const stroke = (id: string, points: number[], tool: Stroke["tool"] = "pen"): Stroke => ({ id, tool, color: "red", points })
const ids = (page: InkPage) => page.strokes.map(({ id }) => id)
const frame = { id: "f", type: "frame", x: 100, y: 50, width: 400, height: 200, name: "1 Intro" }
const fileOf = (...elements: object[]) => JSON.stringify({ type: "excalidraw", version: 2, elements, appState: {}, files: {} })

test.each<[string, boolean, number[], number, number]>([
  ["a stroke's first point", true, [], 0.5, 0.5],
  ["a point too near the last", false, [0.5, 0.5], 0.501, 0.5],
  ["a point far enough from the last", true, [0.5, 0.5], 0.51, 0.5],
  ["a point near across but far down a wide slide", true, [0.5, 0.5], 0.5, 0.505],
  ["a point past the most a stroke keeps", false, Array.from({ length: MAX_STROKE_POINTS * 2 }, (_, index) => (index % 2) * 0.5), 0.9, 0.9],
])("a stroke takes %s: %p", (_, taken, points, x, y) => {
  expect(takesPoint(points, x, y, WIDE)).toBe(taken)
})

test.each<[string, number[], string]>([
  ["one point draws a dot", [0.5, 0.5], "M0.5 0.25L0.5 0.25"],
  ["two points draw a line", [0, 0, 1, 1], "M0 0L1 0.5"],
  ["more points curve through the middle of each pair, toward the point between", [0, 0, 0.5, 1, 1, 0], "M0 0Q0.5 0.5 0.75 0.25L1 0"],
])("%s, a view box one slide width across", (_, points, path) => {
  expect(strokePath(points, WIDE)).toBe(path)
})

test.each<[string, boolean, Stroke, number, number]>([
  ["on a segment", true, stroke("s", [0.1, 0.5, 0.9, 0.5]), 0.5, 0.5],
  ["just past the eraser's reach and the pen's half width", false, stroke("s", [0.1, 0.5, 0.9, 0.5]), 0.5, 0.5 + WIDE * (ERASER_RADIUS + INK_WIDTH.pen / 2) + 0.001],
  ["past the end of a segment", false, stroke("s", [0.1, 0.5, 0.2, 0.5]), 0.5, 0.5],
  ["within a highlighter's wider band", true, stroke("s", [0.1, 0.5, 0.9, 0.5], "highlighter"), 0.5, 0.5 + WIDE * (ERASER_RADIUS + INK_WIDTH.highlighter / 2) - 0.001],
  ["a dot", true, stroke("s", [0.3, 0.3]), 0.305, 0.3],
])("the eraser touches a stroke %s: %p", (_, hit, touched, x, y) => {
  expect(touches(touched, x, y, WIDE)).toBe(hit)
})

test("the eraser passes every place between two it is seen at, no further apart than it reaches", () => {
  expect(eraserSteps(null, 0.5, 0.5, WIDE)).toEqual([[0.5, 0.5]])
  const steps = eraserSteps([0, 0.5], 0.1, 0.5, WIDE)
  expect([steps.length, steps.at(-1)]).toEqual([Math.ceil(0.1 / ERASER_RADIUS), [0.1, 0.5]])
})

test("undo takes back each change to a page and redo brings it again, until a new change", () => {
  const drawn = withStroke(withStroke(EMPTY_PAGE, stroke("a", [0, 0])), stroke("b", [1, 1]))
  const rubbed = erased(drawn, new Set(["a"]))
  const wiped = cleared(rubbed)
  expect([ids(drawn), ids(rubbed), ids(wiped)]).toEqual([["a", "b"], ["b"], []])
  expect([ids(undone(wiped)), ids(undone(undone(wiped))), ids(redone(undone(undone(wiped))))]).toEqual([["b"], ["a", "b"], ["b"]])
  expect(withStroke(undone(wiped), stroke("c", [0, 1])).future).toEqual([])
  expect([undone(EMPTY_PAGE), redone(drawn), erased(drawn, new Set(["x"])), cleared(EMPTY_PAGE)]).toEqual([EMPTY_PAGE, drawn, drawn, EMPTY_PAGE])
})

test("undoing a slide's clear fits the talk only while the other slides leave room for its strokes", () => {
  const half = (id: string) => withStroke(EMPTY_PAGE, stroke(id, Array.from({ length: MAX_TALK_POINTS / 2 + 2 }, () => 0.5)))
  const clearedA = cleared(half("a"))
  expect(talkInkFits(new Map([["A", clearedA]]), "A", undone(clearedA)), "an empty talk").toBe(true)
  const filled = new Map([["A", clearedA], ["B", half("b")]])
  expect([talkInkFits(filled, "A", undone(clearedA)), talkInkFits(filled, "B", cleared(filled.get("B")!))]).toEqual([false, true])
})

test("a full page takes no more strokes, and ink kept on the slide leaves nothing to undo", () => {
  const full = Array.from({ length: MAX_PAGE_STROKES }, (_, index) => stroke(`s${index}`, [0, 0])).reduce(withStroke, EMPTY_PAGE)
  expect(withStroke(full, stroke("more", [0, 0]))).toBe(full)
  const kept = forgotten(withStroke(withStroke(EMPTY_PAGE, stroke("a", [0, 0])), stroke("b", [0, 0])), new Set(["a"]))
  expect(kept).toEqual({ strokes: [stroke("b", [0, 0])], past: [], future: [] })
})

test.each<[string, boolean, unknown]>([
  ["a stroke", true, stroke("s", [0, 0, 1, 1])],
  ["a highlighter's stroke", true, stroke("s", [0.5, 0.5], "highlighter")],
  ["a point off the slide", false, stroke("s", [0, 1.5])],
  ["half a point", false, stroke("s", [0, 0, 1])],
  ["no points", false, stroke("s", [])],
  ["an unknown tool", false, { ...stroke("s", [0, 0]), tool: "spray" }],
  ["an unknown colour", false, { ...stroke("s", [0, 0]), color: "pink" }],
  ["too many points", false, stroke("s", Array.from({ length: MAX_STROKE_POINTS * 2 + 2 }, () => 0))],
  ["a long id", false, stroke("x".repeat(65), [0, 0])],
  ["text", false, "stroke"],
])("%s reads as a stroke: %p", (_, read, value) => {
  expect(isStroke(value)).toBe(read)
})

test("a stroke kept on a slide is a freehand element in its frame, in scene units, at the width, colour and opacity it shows at", () => {
  const kept = freedrawOf(stroke("s", [0.25, 0.5, 0.5, 0.25, 0.75, 0.5], "highlighter"), { left: 100, top: 50, width: 400, height: 200 }, "f", 0, NOW, () => 0.5)
  expect(kept).toMatchObject({
    type: "freedraw",
    x: 200,
    y: 150,
    width: 200,
    height: 50,
    points: [
      [0, 0],
      [100, -50],
      [200, 0],
    ],
    frameId: "f",
    strokeColor: "#e03131",
    strokeWidth: 6.86,
    opacity: 40,
    simulatePressure: true,
    pressures: [],
    version: 1,
    updated: NOW,
  })
  expect(kept.customData).toBeUndefined()
  expect(freedrawOf(stroke("s", [0, 0]), { left: 0, top: 0, width: 10, height: 10 }, "f", 2).customData).toEqual({ slide: { step: 2 } })
})

test("ink kept on a slide goes on top of the drawing where its frame is now, shows from the step each stroke was drawn at, and the drawing still opens whole", () => {
  const moved = { ...frame, x: 1_000 }
  const drawnAt = new Map([["a", 1], ["b", 0]])
  const text = fileWithInk(fileOf(moved), "f", [stroke("a", [0, 0, 1, 1]), stroke("b", [0.5, 0.5])], ({ id }) => drawnAt.get(id)!, NOW)
  const elements = (JSON.parse(text) as { elements: Fields[] }).elements
  expect(elements.map(({ type, x, frameId }) => [type, x, frameId ?? null])).toEqual([
    ["frame", 1_000, null],
    ["freedraw", 1_000, "f"],
    ["freedraw", 1_200, "f"],
  ])
  expect(elements.slice(1).map(stepOf), "a stroke drawn at step 0 shows from the slide's start").toEqual([1, null])
  expect(elements[2]!.points, "a dot holds its point twice").toEqual([
    [0, 0],
    [0, 0],
  ])
  const opened = openDrawing(text, text.length)
  expect("scene" in opened && opened.readOnly).toEqual([])
  expect(slidesOf(elements.filter(isFields)).map(({ id }) => id)).toEqual(["f"])
})

test("ink is not kept on a slide whose frame the file no longer holds", () => {
  expect(() => fileWithInk(fileOf(), "f", [stroke("a", [0, 0])], () => 0)).toThrow(FRAME_GONE)
  expect(() => fileWithInk(fileOf({ ...frame, isDeleted: true }), "f", [stroke("a", [0, 0])], () => 0)).toThrow(FRAME_GONE)
})
