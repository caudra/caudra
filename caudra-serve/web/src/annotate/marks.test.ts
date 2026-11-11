import { describe, expect, test } from "bun:test"
import {
  MAX_LABEL_CHARS,
  MAX_PEN_POINTS,
  MIN_PEN_STEP,
  addPenPoint,
  arrowHead,
  beginMark,
  constrain,
  describeMarks,
  dragMark,
  drawn,
  duplicateMarks,
  extendMark,
  grabAt,
  markSize,
  marksAlong,
  marksInBox,
  moveMarks,
  nextMarker,
  removeMarks,
  straight,
  withFill,
  type Box,
  type Grab,
  type Handle,
  type Mark,
  type MarkSizeName,
  type MarkStyle,
  type Point,
  type ShotElement,
  type Tool
} from "./marks"

const IMAGE = { name: "Screenshot of localhost, visible page", width: 1280, height: 800 }
const HEADER = `Marks the user drew on image "${IMAGE.name}" (1280×800 px), positions in its pixels from the top left:`
const PAGE: ShotElement = { tag: "main", selector: "main", text: "", box: { x: 0, y: 0, width: 1280, height: 800 } }
const CARD: ShotElement = { tag: "div", selector: ".card", text: "", box: { x: 100, y: 100, width: 400, height: 300 } }
const SAVE: ShotElement = { tag: "button", selector: ".save", text: "Save", box: { x: 120, y: 340, width: 80, height: 32 } }
const ELEMENTS = [PAGE, CARD, SAVE]
const STYLE: MarkStyle = { color: "red", size: "medium" }
const marker = (n: number): Extract<Mark, { kind: "marker" }> => ({ kind: "marker", ...STYLE, at: { x: n, y: n }, n })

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
    const mark = extendMark(beginMark("rect", STYLE, from), from, { x: 100, y: 50 })
    expect(mark).toEqual({ kind: "rect", color: "red", size: "medium", x: 100, y: 50, width: 100, height: 100 })
  })

  test.each([
    ["a click draws no arrow", "arrow", { x: 11, y: 11 }, false],
    ["a drag draws an arrow", "arrow", { x: 40, y: 10 }, true],
    ["a thin drag draws no rectangle", "rect", { x: 80, y: 12 }, false],
    ["a click with the pen draws a dot", "pen", { x: 10, y: 10 }, true]
  ] as const)("%s", (_, tool, to, kept) => {
    const from = { x: 10, y: 10 }
    expect(drawn(extendMark(beginMark(tool, STYLE, from), from, to))).toBe(kept)
  })
})

describe("select", () => {
  const SIZE = { width: IMAGE.width, height: IMAGE.height }
  const REACH = 8
  const measure = (text: string, font: number) => (text.length * font) / 2
  const box: Mark = { kind: "rect", color: "red", size: "medium", x: 100, y: 100, width: 200, height: 100 }
  const label: Mark = { kind: "text", color: "red", size: "medium", at: { x: 400, y: 400 }, text: "hello" }
  const pen: Mark = { kind: "pen", color: "red", size: "medium", points: [{ x: 500, y: 500 }, { x: 600, y: 500 }] }
  const arrow: Mark = { kind: "arrow", color: "red", size: "medium", from: { x: 0, y: 0 }, to: { x: 100, y: 100 } }

  test.each<[string, Mark[], Point, Grab | null]>([
    ["a box is held by its edge", [box], { x: 104, y: 150 }, { index: 0, handle: "move" }],
    ["a press inside a box reaches the marker under it", [marker(150), box], { x: 150, y: 150 }, { index: 0, handle: "move" }],
    ["the topmost of two overlapping marks wins", [marker(50), marker(50)], { x: 50, y: 50 }, { index: 1, handle: "move" }],
    ["a label is held anywhere on its background", [label], { x: 430, y: 410 }, { index: 0, handle: "move" }],
    ["a pen stroke is held near its path", [pen], { x: 550, y: 506 }, { index: 0, handle: "move" }],
    ["a press far from every mark holds none", [box, label, pen], { x: 900, y: 100 }, null]
  ])("%s", (_, list, point, grab) => {
    expect(grabAt(list, null, point, REACH, SIZE, measure)).toEqual(grab)
  })

  test("the selected box's corner is a handle, and the unselected box's corner moves it", () => {
    expect(grabAt([box], 0, { x: 302, y: 198 }, REACH, SIZE, measure)).toEqual({ index: 0, handle: "se" })
    expect(grabAt([box], null, { x: 302, y: 198 }, REACH, SIZE, measure)).toEqual({ index: 0, handle: "move" })
  })

  test.each<[string, Mark, Handle, Point, Mark]>([
    ["moving a box shifts it", box, "move", { x: 50, y: 20 }, { ...box, x: 150, y: 120 }],
    ["a mark moved past the edge stops at it", box, "move", { x: -500, y: 0 }, { ...box, x: 0 }],
    ["moving a pen stroke shifts every point", pen, "move", { x: 10, y: 10 }, { ...pen, points: [{ x: 510, y: 510 }, { x: 610, y: 510 }] }],
    ["a corner resizes the box", box, "se", { x: 50, y: 60 }, { ...box, width: 250, height: 160 }],
    ["a corner dragged past the opposite one flips the box", box, "nw", { x: 300, y: 200 }, { ...box, x: 300, y: 200, width: 100, height: 100 }],
    ["an arrow's tip moves alone", arrow, "to", { x: 50, y: 20 }, { ...arrow, to: { x: 150, y: 120 } }],
    ["an arrow's tail stops at the image edge", arrow, "from", { x: -50, y: 0 }, arrow]
  ])("%s", (_, mark, handle, by, moved) => {
    const from = { x: 640, y: 400 }
    expect(dragMark(mark, handle, from, { x: from.x + by.x, y: from.y + by.y }, SIZE)).toEqual(moved)
  })

  test.each<[string, Tool, Point, Point, Point]>([
    ["a box turns square on its longer side", "rect", { x: 100, y: 100 }, { x: 150, y: 120 }, { x: 150, y: 150 }],
    ["a square keeps the drag's direction", "rect", { x: 100, y: 100 }, { x: 40, y: 130 }, { x: 40, y: 160 }],
    ["a square shrinks to stay inside the image", "rect", { x: 1250, y: 100 }, { x: 1280, y: 200 }, { x: 1280, y: 130 }],
    ["an arrow turns to the nearest 15° and keeps its length", "arrow", { x: 100, y: 100 }, { x: 200, y: 110 }, { x: 100 + Math.hypot(100, 10), y: 100 }],
    ["a turned arrow shortens to stay inside the image", "arrow", { x: 1200, y: 50 }, { x: 1260, y: 0 }, { x: 1250, y: 0 }],
    ["the pen ignores it", "pen", { x: 0, y: 0 }, { x: 10, y: 3 }, { x: 10, y: 3 }]
  ])("with Shift, %s", (_, kind, from, to, end) => {
    const point = constrain(kind, from, to, SIZE)
    expect(point.x).toBeCloseTo(end.x)
    expect(point.y).toBeCloseTo(end.y)
  })

  test("with Shift, a corner makes a square around the opposite corner, and a move keeps to one axis", () => {
    expect(dragMark(box, "se", { x: 640, y: 400 }, { x: 690, y: 410 }, SIZE, true)).toEqual({ ...box, width: 250, height: 250 })
    expect(straight({ x: 0, y: 0 }, { x: 30, y: -10 })).toEqual({ x: 30, y: 0 })
  })

  test.each<[string, Mark[], number[], Mark[]]>([
    ["markers after a deleted one count down", [marker(1), marker(2), marker(3)], [1], [marker(1), { ...marker(3), n: 2 }]],
    ["deleting another mark keeps the numbers", [marker(1), box, marker(2)], [1], [marker(1), marker(2)]],
    [
      "markers count down once for each deleted marker before them",
      [marker(1), marker(2), marker(3), marker(4)],
      [2, 0],
      [{ ...marker(2), n: 1 }, { ...marker(4), n: 2 }]
    ]
  ])("%s", (_, list, indices, left) => {
    expect(removeMarks(list, indices)).toEqual(left)
  })

  test("selected marks move together and stop together at the image's edge", () => {
    const moved = moveMarks([box, marker(150), label], [0, 1], -150, 10, SIZE)
    expect(moved).toEqual([{ ...box, x: 0, y: 110 }, { ...marker(150), at: { x: 50, y: 160 } }, label])
  })

  test("copies land offset on top of the list, selected, with the next marker numbers", () => {
    const { list, indices } = duplicateMarks([marker(1), box], [1, 0], 10, SIZE)
    expect(list).toEqual([marker(1), box, { ...box, x: 110, y: 110 }, { ...marker(1), at: { x: 11, y: 11 }, n: 2 }])
    expect(indices).toEqual([2, 3])
  })

  test("copies of a mark at the image's edge stay inside it", () => {
    const edge: Mark = { ...box, x: SIZE.width - box.width }
    expect(duplicateMarks([edge], [0], 10, SIZE).list[1]).toEqual({ ...edge, y: box.y + 10 })
  })

  test("a filled box is held anywhere inside, and an empty one only by its edge", () => {
    const inside = { x: 200, y: 150 }
    expect(grabAt([withFill(box, true)], null, inside, REACH, SIZE, measure)).toEqual({ index: 0, handle: "move" })
    expect(grabAt([box], null, inside, REACH, SIZE, measure)).toBeNull()
    expect(withFill(withFill(box, true), false)).toEqual(box)
  })

  test("an eraser drag catches a thin stroke it crosses between its ends, and nothing it misses", () => {
    const stroke: Mark = { kind: "pen", color: "red", size: "small", points: [{ x: 500, y: 0 }, { x: 500, y: 800 }] }
    expect(marksAlong([box, stroke], { x: 400, y: 400 }, { x: 600, y: 400 }, REACH, SIZE, measure)).toEqual([1])
  })

  test.each<[string, Box, number[]]>([
    ["a box around two marks picks both", { x: 90, y: 90, width: 220, height: 120 }, [0, 1]],
    ["a box around part of a mark leaves it out", { x: 120, y: 120, width: 60, height: 60 }, [0]],
    ["a box over nothing picks nothing", { x: 900, y: 0, width: 100, height: 100 }, []]
  ])("%s", (_, area, picked) => {
    expect(marksInBox([marker(150), box, label], area, SIZE, measure)).toEqual(picked)
  })
})

test.each([
  ["the first marker is 1", [], 1],
  ["after undoing marker 3, the next is 3 again", [marker(1), marker(2), marker(3)].slice(0, -1), 3]
])("%s", (_, list: Mark[], next) => {
  expect(nextMarker(list)).toBe(next)
})

test.each<[string, number, number, MarkSizeName, number]>([
  ["a small image keeps the floor", 400, 300, "medium", 3],
  ["a screen-sized image", 1280, 800, "medium", 3.2],
  ["the same screen at twice the density", 1600, 2560, "medium", 6.4],
  ["a small mark is thinner, even at the floor", 400, 300, "small", 1.8],
  ["an extra large mark is three times as thick", 1280, 800, "huge", 9.6]
])("marks follow the image's long side and their size: %s", (_, width, height, size, stroke) => {
  const metrics = markSize({ width, height }, size)
  expect(metrics.stroke).toBeCloseTo(stroke)
  expect(metrics.head).toBeCloseTo(stroke * 5)
  expect(metrics.marker).toBeCloseTo(stroke * 4)
  expect(metrics.font).toBeCloseTo(stroke * 5)
})

describe("description", () => {
  test.each([
    [
      "an arrow names the smallest element under its tip",
      { kind: "arrow", color: "red", size: "medium", from: { x: 600, y: 600 }, to: { x: 150, y: 350 } },
      `- red arrow from (600, 600) to (150, 350), pointing at <button> .save "Save"`
    ],
    [
      "a rectangle names the element it covers best",
      { kind: "rect", color: "blue", size: "medium", x: 90, y: 95, width: 420, height: 310 },
      "- blue rectangle 420×310 at (90, 95), around <div> .card"
    ],
    [
      "a highlight says so",
      { kind: "rect", color: "yellow", size: "medium", x: 110, y: 330, width: 100, height: 50, fill: true },
      `- yellow highlighted rectangle 100×50 at (110, 330), around <button> .save "Save"`
    ],
    [
      "a marker names the element it sits on",
      { kind: "marker", color: "green", size: "medium", at: { x: 700, y: 50 }, n: 2 },
      "- green marker 2 at (700, 50), on <main> main"
    ],
    [
      "a pen stroke gives its bounds",
      { kind: "pen", color: "yellow", size: "medium", points: [{ x: 110, y: 110 }, { x: 490.4, y: 390.6 }] },
      "- yellow pen stroke within 380×281 at (110, 110), around <div> .card"
    ],
    [
      "a mark outside every element names none",
      { kind: "text", color: "red", size: "medium", at: { x: 2000, y: 2000 }, text: " too\nlong " },
      '- red label "too long" at (2000, 2000)'
    ]
  ] as const)("%s", (_, mark, line) => {
    expect(describeMarks([mark as Mark], IMAGE, ELEMENTS)).toBe(`${HEADER}\n${line}`)
  })

  test("labels from the user are clipped", () => {
    const text = describeMarks([{ kind: "text", color: "red", size: "medium", at: { x: 0, y: 0 }, text: "x".repeat(500) }], IMAGE)
    expect(text).toContain(`"${"x".repeat(MAX_LABEL_CHARS - 1)}…"`)
  })

  test("an image without elements lists the marks alone", () => {
    expect(describeMarks([marker(1)], IMAGE)).toBe(`${HEADER}\n- red marker 1 at (1, 1)`)
  })
})
