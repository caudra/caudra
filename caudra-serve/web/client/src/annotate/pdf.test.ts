import { expect, test } from "bun:test"

import type { Mark } from "./marks"
import { pageMarks, shownMarks, type PageView } from "./pdf"
import { SIDECAR_FORMAT, SIDECAR_VERSION, annotated, sidecarMarks, type Note, type PdfSource, type Sidecar } from "./sidecar"

/** A page cropped to 100×200 user units, 10 units right of and 20 above the origin of user space. */
const VIEW_BOX = [10, 20, 110, 220]
/** The page drawn at scale 2 at each turn, as pdf.js's `PageViewport` draws it. */
const VIEWS: Record<number, PageView> = {
  0: { viewBox: VIEW_BOX, transform: [2, 0, 0, -2, -20, 440], width: 200, height: 400 },
  90: { viewBox: VIEW_BOX, transform: [0, 2, 2, 0, -40, -20], width: 400, height: 200 },
  180: { viewBox: VIEW_BOX, transform: [-2, 0, 0, 2, 220, -40], width: 200, height: 400 },
  270: { viewBox: VIEW_BOX, transform: [0, -2, -2, 0, 440, 220], width: 400, height: 200 }
}
const BOX: Mark = { kind: "rect", color: "red", size: "medium", x: 10, y: 30, width: 40, height: 20 }
const ACROSS: Mark = { kind: "arrow", color: "blue", size: "small", from: { x: 0, y: 0 }, to: { x: 100, y: 200 } }
const MARKS: Mark[] = [
  BOX,
  ACROSS,
  { kind: "pen", color: "green", size: "large", points: [{ x: 1.25, y: 2.5 }, { x: 99.75, y: 150 }] },
  { kind: "text", color: "yellow", size: "huge", at: { x: 60, y: 70 }, text: "total" },
  { kind: "marker", color: "red", size: "small", at: { x: 33.33, y: 66.67 }, n: 1 }
]
const CREATED = "2026-11-24T10:00:00.000Z"
const LATER = "2026-11-25T08:30:00.000Z"
const SOURCE: PdfSource = { name: "spec.pdf", sha256: "a".repeat(64), media: "pdf", pages: 3 }
const ON_FIRST: Note = { id: "n1", text: "total is wrong", created: CREATED, target: { type: "pdf", page: 1, box: { x: 10, y: 30, width: 40, height: 20 } }, marks: [BOX] }
const ON_SECOND: Note = { id: "n2", created: CREATED, target: { type: "pdf", page: 2, box: { x: 100, y: 200, width: 0, height: 0 } }, marks: [ACROSS] }
const UNMARKED: Note = { id: "agent-1", text: "check the units", created: CREATED, target: { type: "pdf", page: 1, box: { x: 0, y: 0, width: 100, height: 200 } }, marks: [] }
const SIDECAR: Sidecar = { format: SIDECAR_FORMAT, version: SIDECAR_VERSION, source: SOURCE, notes: [ON_FIRST, ON_SECOND, UNMARKED] }

test.each<[number, Mark, Mark]>([
  [0, { ...BOX, x: 20, y: 60, width: 80, height: 40 }, { ...ACROSS, from: { x: 0, y: 0 }, to: { x: 200, y: 400 } }],
  [90, { ...BOX, x: 300, y: 20, width: 40, height: 80 }, { ...ACROSS, from: { x: 400, y: 0 }, to: { x: 0, y: 200 } }],
  [180, { ...BOX, x: 100, y: 300, width: 80, height: 40 }, { ...ACROSS, from: { x: 200, y: 400 }, to: { x: 0, y: 0 } }],
  [270, { ...BOX, x: 60, y: 100, width: 40, height: 80 }, { ...ACROSS, from: { x: 0, y: 200 }, to: { x: 400, y: 0 } }]
])("on a cropped page turned %i°, marks show where the turn takes them", (rotate, box, across) => {
  expect(shownMarks(VIEWS[rotate]!, [BOX, ACROSS])).toEqual([box, across])
})

test.each([0, 90, 180, 270])("marks drawn on a cropped page turned %i° come back in the page's own units", (rotate) => {
  const view = VIEWS[rotate]!
  expect(pageMarks(view, shownMarks(view, MARKS))).toEqual(MARKS)
})

test("a mark drawn past the page stays on it, to a hundredth of a unit", () => {
  const drawn: Mark = { ...ACROSS, from: { x: -12, y: 20.123 }, to: { x: 250, y: 401 } }
  expect(pageMarks(VIEWS[0]!, [drawn])).toEqual([{ ...ACROSS, from: { x: 0, y: 10.06 }, to: { x: 100, y: 200 } }])
})

test("the editor holds the marks of one page, and its edits keep the notes on the others", () => {
  const view = VIEWS[90]!
  const edited = pageMarks(view, shownMarks(view, sidecarMarks(SIDECAR, 1)))
  expect(edited.map((mark) => mark.kind)).toEqual(["rect"])
  expect(annotated(SIDECAR, edited, SOURCE, LATER, 1)).toEqual(SIDECAR)
  expect(annotated(SIDECAR, [], SOURCE, LATER, 1).notes).toEqual([ON_SECOND, UNMARKED])
})

test("a mark new on a page becomes a note on that page", () => {
  const added: Mark = { ...BOX, x: 5, y: 6, width: 7, height: 8 }
  const { notes } = annotated(SIDECAR, [...sidecarMarks(SIDECAR, 3), added], SOURCE, LATER, 3)
  expect(notes).toEqual([...SIDECAR.notes, { id: "n3", created: LATER, target: { type: "pdf", page: 3, box: { x: 5, y: 6, width: 7, height: 8 } }, marks: [added] }])
})
