import { expect, mock, test } from "bun:test"

import { boxPlacement, comparePdfs, NO_PAGE_CHANGES, oneSidedRows, PDF_DIFF_ROUTE, pdfRows, pdfSummary, rowName, type PageChange, type PdfDiff, type PdfRow } from "./pdf-diff"

/** An A5 page in points. */
const A5 = { width: 419.53, height: 595.28 }
const CHANGED: PageChange = { a: 3, b: 4, text_changes: [{ removed: "house", added: "barn" }], omitted_text_changes: 0, boxes: [{ x: 100, y: 50, w: 40, h: 12 }], changed_ratio: 0.02 }
const INSERTED: PageChange = { a: null, b: 2, text_changes: [], omitted_text_changes: 0, boxes: [{ x: 0, y: 0, w: A5.width, h: A5.height }], changed_ratio: 1 }
const DIFF: PdfDiff = {
  alignment: [{ a: 1, b: 1 }, { a: null, b: 2 }, { a: 2, b: 3 }, { a: 3, b: 4 }, { a: 4, b: null }],
  pages: [INSERTED, CHANGED, { ...INSERTED, a: 4, b: null }],
  changed_ratio: 0.4,
}

test("aligned pages sit side by side, and a page on one side only sits beside a gap", () => {
  expect(pdfRows(DIFF)).toEqual([
    { old: 1, new: 1, change: "same", page: null },
    { old: null, new: 2, change: "added", page: INSERTED },
    { old: 2, new: 3, change: "same", page: null },
    { old: 3, new: 4, change: "changed", page: CHANGED },
    { old: 4, new: null, change: "removed", page: { ...INSERTED, a: 4, b: null } },
  ])
})

test.each([
  ["old", [{ old: 1, new: null, change: "removed", page: null }, { old: 2, new: null, change: "removed", page: null }]],
  ["new", [{ old: null, new: 1, change: "added", page: null }, { old: null, new: 2, change: "added", page: null }]],
] as const)("a PDF on the %s side only fills that side", (side, rows) => {
  expect(oneSidedRows(side, 2)).toEqual([...rows])
})

test.each([
  [pdfRows(DIFF), "1 page changed, 1 page added, 1 page removed"],
  [oneSidedRows("new", 3), "3 pages added"],
  [pdfRows({ alignment: [{ a: 1, b: 1 }], pages: [], changed_ratio: 0 }), NO_PAGE_CHANGES],
] as const)("the summary counts what changed: %#", (rows, said) => {
  expect(pdfSummary(rows)).toBe(said)
})

test.each([
  [{ old: 2, new: 2 }, "Page 2"],
  [{ old: 3, new: 4 }, "Page 3 → 4"],
  [{ old: null, new: 2 }, "Page 2 added"],
  [{ old: 5, new: null }, "Page 5 removed"],
] as const)("a row is named by its pages: %p", (pages, name) => {
  expect(rowName({ ...pages, change: "same", page: null } satisfies PdfRow)).toBe(name)
})

test.each([
  ["at the page's own size", 419.53, { left: 100, top: 50, width: 40, height: 12 }],
  ["at half its size", 419.53 / 2, { left: 50, top: 25, width: 20, height: 6 }],
  ["at twice its size", 419.53 * 2, { left: 200, top: 100, width: 80, height: 24 }],
] as const)("a box in points lands on the page drawn %s", (_, shownWidth, placement) => {
  const placed = boxPlacement(CHANGED.boxes[0]!, A5, shownWidth)
  for (const [key, value] of Object.entries(placement)) expect(placed[key as keyof typeof placed]).toBeCloseTo(value, 6)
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
