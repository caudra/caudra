import { describe, expect, test } from "bun:test"
import {
  MAX_LABEL_CHARS,
  MAX_PEN_POINTS,
  MIN_PEN_STEP,
  addPenPoint,
  arrowHead,
  beginMark,
  describeMarks,
  drawn,
  extendMark,
  markSize,
  nextMarker,
  type Mark,
  type Point,
  type ShotElement
} from "./marks"

const IMAGE = { name: "Screenshot of localhost, visible page", width: 1280, height: 800 }
const HEADER = `Marks the user drew on image "${IMAGE.name}" (1280×800 px), positions in its pixels from the top left:`
const PAGE: ShotElement = { tag: "main", selector: "main", text: "", box: { x: 0, y: 0, width: 1280, height: 800 } }
const CARD: ShotElement = { tag: "div", selector: ".card", text: "", box: { x: 100, y: 100, width: 400, height: 300 } }
const SAVE: ShotElement = { tag: "button", selector: ".save", text: "Save", box: { x: 120, y: 340, width: 80, height: 32 } }
const ELEMENTS = [PAGE, CARD, SAVE]
const marker = (n: number): Mark => ({ kind: "marker", color: "red", at: { x: n, y: n }, n })

describe("arrowhead", () => {
  test.each([
    ["right", { x: 0, y: 0 }, { x: 100, y: 0 }],
    ["down", { x: 0, y: 0 }, { x: 0, y: 100 }],
    ["down and left", { x: 50, y: 50 }, { x: 10, y: 90 }]
  ])("the head of an arrow pointing %s sits behind the tip, symmetric about the shaft", (_, from, to) => {
    const head = 20
    const [left, right] = arrowHead(from, to, head)
    const shaft = Math.atan2(to.y - from.y, to.x - from.x)
    for (const corner of [left, right]) expect(Math.hypot(corner.x - to.x, corner.y - to.y)).toBeCloseTo(head)
    const middle = { x: (left.x + right.x) / 2, y: (left.y + right.y) / 2 }
    expect(Math.atan2(to.y - middle.y, to.x - middle.x)).toBeCloseTo(shaft)
  })
})

describe("pen", () => {
  test.each([
    ["a point closer than the step is dropped", { x: MIN_PEN_STEP / 2, y: 0 }, 1],
    ["a point a step away is kept", { x: MIN_PEN_STEP, y: 0 }, 2]
  ])("%s", (_, point: Point, length) => {
    expect(addPenPoint([{ x: 0, y: 0 }], point)).toHaveLength(length)
  })

  test("a stroke stops at the most points it takes", () => {
    const full = Array.from({ length: MAX_PEN_POINTS }, (_, x) => ({ x: x * MIN_PEN_STEP, y: 0 }))
    expect(addPenPoint(full, { x: -100, y: -100 })).toBe(full)
  })
})

describe("drags", () => {
  test("a rectangle spans the drag whichever way it goes", () => {
    const from = { x: 200, y: 150 }
    const mark = extendMark(beginMark("rect", "red", from), from, { x: 100, y: 50 })
    expect(mark).toEqual({ kind: "rect", color: "red", x: 100, y: 50, width: 100, height: 100 })
  })

  test.each([
    ["a click draws no arrow", "arrow", { x: 11, y: 11 }, false],
    ["a drag draws an arrow", "arrow", { x: 40, y: 10 }, true],
    ["a thin drag draws no rectangle", "rect", { x: 80, y: 12 }, false],
    ["a click with the pen draws a dot", "pen", { x: 10, y: 10 }, true]
  ] as const)("%s", (_, tool, to, kept) => {
    const from = { x: 10, y: 10 }
    expect(drawn(extendMark(beginMark(tool, "red", from), from, to))).toBe(kept)
  })
})

test.each([
  ["the first marker is 1", [], 1],
  ["after undoing marker 3, the next is 3 again", [marker(1), marker(2), marker(3)].slice(0, -1), 3]
])("%s", (_, list: Mark[], next) => {
  expect(nextMarker(list)).toBe(next)
})

test.each([
  ["a small image keeps the floor", 400, 300, 3],
  ["a screen-sized image", 1280, 800, 3.2],
  ["the same screen at twice the density", 1600, 2560, 6.4]
])("marks follow the image's long side: %s", (_, width, height, stroke) => {
  expect(markSize(width, height)).toEqual({ stroke, head: stroke * 5, marker: stroke * 4, font: stroke * 5 })
})

describe("description", () => {
  test.each([
    [
      "an arrow names the smallest element under its tip",
      { kind: "arrow", color: "red", from: { x: 600, y: 600 }, to: { x: 150, y: 350 } },
      `- red arrow from (600, 600) to (150, 350), pointing at <button> .save "Save"`
    ],
    [
      "a rectangle names the element it covers best",
      { kind: "rect", color: "blue", x: 90, y: 95, width: 420, height: 310 },
      "- blue rectangle 420×310 at (90, 95), around <div> .card"
    ],
    [
      "a marker names the element it sits on",
      { kind: "marker", color: "green", at: { x: 700, y: 50 }, n: 2 },
      "- green marker 2 at (700, 50), on <main> main"
    ],
    [
      "a pen stroke gives its bounds",
      { kind: "pen", color: "yellow", points: [{ x: 110, y: 110 }, { x: 490.4, y: 390.6 }] },
      "- yellow pen stroke within 380×281 at (110, 110), around <div> .card"
    ],
    [
      "a mark outside every element names none",
      { kind: "text", color: "red", at: { x: 2000, y: 2000 }, text: " too\nlong " },
      '- red label "too long" at (2000, 2000)'
    ]
  ] as const)("%s", (_, mark, line) => {
    expect(describeMarks([mark as Mark], IMAGE, ELEMENTS)).toBe(`${HEADER}\n${line}`)
  })

  test("labels from the user are clipped", () => {
    const text = describeMarks([{ kind: "text", color: "red", at: { x: 0, y: 0 }, text: "x".repeat(500) }], IMAGE)
    expect(text).toContain(`"${"x".repeat(MAX_LABEL_CHARS - 1)}…"`)
  })

  test("an image without elements lists the marks alone", () => {
    expect(describeMarks([marker(1)], IMAGE)).toBe(`${HEADER}\n- red marker 1 at (1, 1)`)
  })
})
