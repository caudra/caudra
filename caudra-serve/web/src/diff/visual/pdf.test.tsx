import { afterEach, beforeEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import type { PDFDocumentProxy } from "pdfjs-dist"

import { SIDE_LABELS } from "#web/binary/diff"
import type { BinarySideName, BinarySource } from "#web/binary/source"
import { fakeIntersections, FakeObserver, restoreIntersections } from "#web/test/intersection"
import { MAX_PDF_PAGES, MAX_PDF_SIDE_BYTES, pdfRows, type PageSize } from "./pdf-diff"

/** pdf.js draws nothing here, and the viewer's worker URL does not import outside Vite. Bun keeps
 * one mock of a module across test files and cannot add exports to it, so every mock of the viewer
 * names the same exports. */
void mock.module("#web/media/pdf-viewer", () => ({ default: () => null, PdfPage: () => null }))
const { PASSWORD_PROTECTED, pdfKind, tooLargeToCompare, tooManyPages } = await import("./pdf")

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PATH = "report.pdf"
const PDF_TYPE = "application/pdf"
/** A US Letter page in points, as pdf.js measures one whatever its user unit. */
const LETTER: PageSize = { width: 612, height: 792 }
/** The same page as the engine measures it under a user unit of 2. */
const LETTER_AT_UNIT_2: PageSize = { width: LETTER.width * 2, height: LETTER.height * 2 }
/** The narrowest a page is drawn, which a pane that never measured its room draws at. */
const SHOWN_WIDTH = 80
/** A standard security handler whose user password is not empty, so opening asks for one. */
const ENCRYPTED = `/Encrypt << /Filter /Standard /V 1 /R 2 /O <${"11".repeat(32)}> /U <${"22".repeat(32)}> /P -4 >> /ID [<${"33".repeat(16)}> <${"33".repeat(16)}>]`
const mounted: Root[] = []

/** A one-page PDF, its trailer holding `trailer` as well. */
const pdf = (trailer = "") => new TextEncoder().encode([
  "%PDF-1.4",
  "1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj",
  "2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj",
  `3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 ${LETTER.width} ${LETTER.height}] >> endobj`,
  `trailer << /Root 1 0 R ${trailer} >>`,
  "%%EOF",
].join("\n"))

/** A source whose old side is `bytes`, `size` long as it describes itself, which records its reads. */
function source(bytes: Uint8Array, size = bytes.length) {
  const read = mock(async () => bytes)
  const url = mock(async () => PATH)
  const described: BinarySource = { path: PATH, side: side => side === "old" ? { size, kind: PDF_TYPE } : null, url, read }
  return { described, read, url }
}

const loaded = (pages: number) => ({ bytes: new Uint8Array(), document: { numPages: pages } as PDFDocumentProxy })
const measuredAs = (size: PageSize) => ({ bytes: new Uint8Array(), document: { getPage: async () => ({ getViewport: () => size }) } as unknown as PDFDocumentProxy })
const signal = () => new AbortController().signal

beforeEach(() => fakeIntersections())

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  restoreIntersections()
})

test("a side past the size limit is refused before any of it is read", async () => {
  const { described, read, url } = source(pdf(), MAX_PDF_SIDE_BYTES + 1)
  await expect(pdfKind.load(described, "old", signal())).rejects.toThrow(tooLargeToCompare("old"))
  expect(read).not.toHaveBeenCalled()
  expect(url).not.toHaveBeenCalled()
})

test("the size limit is said in the server's units", () => {
  expect(tooLargeToCompare("old")).toBe(`${SIDE_LABELS.old}: Caudra compares PDFs of up to 64 MiB, and this one is larger.`)
})

test("a PDF opens into a document of its pages", async () => {
  const side = await pdfKind.load(source(pdf()).described, "old", signal())
  expect(side.document.numPages).toBe(1)
  pdfKind.release!(side)
})

test("a PDF behind a password is refused as one", async () => {
  await expect(pdfKind.load(source(pdf(ENCRYPTED)).described, "old", signal())).rejects.toThrow(`${SIDE_LABELS.old}: ${PASSWORD_PROTECTED}`)
})

test.each(["old", "new"] as const)("a PDF on the %s side only past the page limit is refused, as the server refuses one of two", async (side: BinarySideName) => {
  const pages = MAX_PDF_PAGES + 1
  const sides = side === "old" ? { old: loaded(pages), new: null } : { old: null, new: loaded(pages) }
  await expect(pdfKind.compare(sides, undefined, signal())).rejects.toThrow(tooManyPages(side, pages))
})

test("a PDF on one side only at the page limit gets a row a page", async () => {
  expect(await pdfKind.compare({ old: null, new: loaded(MAX_PDF_PAGES) }, undefined, signal())).toHaveLength(MAX_PDF_PAGES)
})

test("boxes are placed by the engine's page size, which a user unit makes differ from pdf.js's", async () => {
  const rows = pdfRows({
    alignment: [{ a: 1, b: 1, a_size: LETTER_AT_UNIT_2, b_size: LETTER_AT_UNIT_2 }],
    pages: [{ a: 1, b: 1, text_changes: [], omitted_text_changes: 0, boxes: [{ x: LETTER.width, y: 0, w: LETTER.width, h: LETTER.height }], changed_ratio: 0.5 }],
    changed_ratio: 0.5,
  })
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  const sides = { old: measuredAs(LETTER), new: measuredAs(LETTER) }
  await act(async () => root.render(<pdfKind.View source={source(pdf()).described} sides={sides} changes={rows} options={undefined} setOptions={() => {}} />))
  FakeObserver.reportWithin(container, true)
  await act(async () => {})
  const boxes = [...container.querySelectorAll<HTMLElement>('figure [data-change="changed"]')]
  expect(boxes).toHaveLength(2)
  for (const box of boxes) {
    expect(parseFloat(box.style.left)).toBeCloseTo(SHOWN_WIDTH / 2, 6)
    expect(parseFloat(box.style.width)).toBeCloseTo(SHOWN_WIDTH / 2, 6)
    expect(parseFloat(box.style.height)).toBeCloseTo(SHOWN_WIDTH * LETTER.height / LETTER.width / 2, 6)
  }
})
