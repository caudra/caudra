import { expect, mock, test } from "bun:test"

import { boxPlacement, comparePdfs, NO_PAGE_CHANGES, oneSidedRows, PDF_DIFF_ROUTE, pdfDiffSchema, pdfRows, pdfSummary, rowName, type PageChange, type PdfDiff, type PdfRow } from "./pdf-diff"

/** An A5 page in points. */
const A5 = { width: 419.53, height: 595.28 }
/** An A4 page in points. */
const A4 = { width: 595.28, height: 841.89 }
const UNMEASURED = { old: null, new: null }
const CHANGED: PageChange = { a: 3, b: 4, text_changes: [{ removed: "house", added: "barn" }], omitted_text_changes: 0, boxes: [{ x: 100, y: 50, w: 40, h: 12 }], changed_ratio: 0.02 }
const INSERTED: PageChange = { a: null, b: 2, text_changes: [], omitted_text_changes: 0, boxes: [{ x: 0, y: 0, w: A5.width, h: A5.height }], changed_ratio: 1 }
/** A change too small to make a share of the page once rounded, which still boxed what changed. */
const SPECK: PageChange = { a: 1, b: 1, text_changes: [], omitted_text_changes: 0, boxes: [{ x: 10, y: 10, w: 1, h: 1 }], changed_ratio: 0 }
const DIFF: PdfDiff = {
  alignment: [{ a: 1, b: 1 }, { a: null, b: 2 }, { a: 2, b: 3 }, { a: 3, b: 4 }, { a: 4, b: null }],
  pages: [INSERTED, CHANGED, { ...INSERTED, a: 4, b: null }],
  changed_ratio: 0.4,
}

test("aligned pages sit side by side, and a page on one side only sits beside a gap", () => {
  expect(pdfRows(DIFF)).toEqual([
    { old: 1, new: 1, change: "same", page: null, points: UNMEASURED },
    { old: null, new: 2, change: "added", page: INSERTED, points: UNMEASURED },
    { old: 2, new: 3, change: "same", page: null, points: UNMEASURED },
    { old: 3, new: 4, change: "changed", page: CHANGED, points: UNMEASURED },
    { old: 4, new: null, change: "removed", page: { ...INSERTED, a: 4, b: null }, points: UNMEASURED },
  ])
})

test("a row keeps each page's size as the engine measured it", () => {
  const diff = { alignment: [{ a: 1, b: 1, a_size: A5, b_size: A4 }, { a: null, b: 2, a_size: null, b_size: A4 }], pages: [], changed_ratio: 0 }
  expect(pdfRows(pdfDiffSchema.parse(diff)).map(row => row.points)).toEqual([{ old: A5, new: A4 }, { old: null, new: A4 }])
})

test.each([
  ["old", [{ old: 1, new: null, change: "removed", page: null, points: UNMEASURED }, { old: 2, new: null, change: "removed", page: null, points: UNMEASURED }]],
  ["new", [{ old: null, new: 1, change: "added", page: null, points: UNMEASURED }, { old: null, new: 2, change: "added", page: null, points: UNMEASURED }]],
] as const)("a PDF on the %s side only fills that side", (side, rows) => {
  expect(oneSidedRows(side, 2)).toEqual([...rows])
})

test.each([
  [pdfRows(DIFF), "1 page changed, 1 page added, 1 page removed"],
  [oneSidedRows("new", 3), "3 pages added"],
  [pdfRows({ alignment: [{ a: 1, b: 1 }], pages: [], changed_ratio: 0 }), NO_PAGE_CHANGES],
  [pdfRows({ alignment: [{ a: 1, b: 1 }], pages: [SPECK], changed_ratio: 0 }), "1 page changed"],
] as const)("the summary counts what changed: %#", (rows, said) => {
  expect(pdfSummary(rows)).toBe(said)
})

test("a listed page changed, even when the share of it that changed rounds to nothing", () => {
  expect(pdfRows({ alignment: [{ a: 1, b: 1 }], pages: [SPECK], changed_ratio: 0 })[0]!.change).toBe("changed")
})

test.each([
  [{ old: 2, new: 2 }, "Page 2"],
  [{ old: 3, new: 4 }, "Page 3 → 4"],
  [{ old: null, new: 2 }, "Page 2 added"],
  [{ old: 5, new: null }, "Page 5 removed"],
] as const)("a row is named by its pages: %p", (pages, name) => {
  expect(rowName({ ...pages, change: "same", page: null, points: UNMEASURED } satisfies PdfRow)).toBe(name)
})

const scaled = (scale: number) => ({ width: A5.width * scale, height: A5.height * scale })
const BOX = CHANGED.boxes[0]!

test.each([
  ["at the page's own size", BOX, A5, scaled(1), { left: 100, top: 50, width: 40, height: 12 }],
  ["at half its size", BOX, A5, scaled(0.5), { left: 50, top: 25, width: 20, height: 6 }],
  ["at twice its size", BOX, A5, scaled(2), { left: 200, top: 100, width: 80, height: 24 }],
  ["from points twice those pdf.js measures, as a user unit of 2 makes them", BOX, scaled(2), scaled(1), { left: 50, top: 25, width: 20, height: 6 }],
  ["cut where it spills past the page's right and bottom edges", { x: 400, y: 580, w: 100, h: 100 }, A5, scaled(1), { left: 400, top: 580, width: A5.width - 400, height: A5.height - 580 }],
] as const)("a box in points lands on the page drawn %s", (_, box, points, shown, placement) => {
  const placed = boxPlacement(box, points, shown)
  for (const [key, value] of Object.entries(placement)) expect(placed?.[key as keyof typeof placement]).toBeCloseTo(value, 6)
})

test("a box from a larger page that falls past the smaller page's edge is not drawn on it", () => {
  expect(boxPlacement({ x: 100, y: A5.height + 10, w: 40, h: 12 }, A5, scaled(1))).toBeNull()
})

test("both PDFs go in one body, the old one's length in the query", async () => {
  const send = mock(async (_path: string, _init?: RequestInit) => Response.json(DIFF))
  const diff = await comparePdfs(new Uint8Array([1, 2, 3]), new Uint8Array([4, 5]), send, new AbortController().signal)
  expect(diff).toEqual(DIFF)
  const [path, init] = send.mock.calls[0]!
  expect(path).toBe(`/api/n/self${PDF_DIFF_ROUTE}?old_bytes=3`)
  expect(init?.method).toBe("POST")
  expect([...(init?.body as Uint8Array)]).toEqual([1, 2, 3, 4, 5])
})
