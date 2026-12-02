import { expect, test } from "bun:test"

import { BAD_HEAD, NO_PREVIEW, editorPlace, includedChanged, inWorktree, isTypst, typstPreviewed, typstProblems, typstReply, type TypstDiagnostic, type TypstReply } from "@/workbench/typst"

const PATH = "report.typ"
const OTHER = "chapters/intro.typ"
const PACKAGE_FILE = "@preview/cetz:0.5.3/src/lib.typ"
const PDF = new TextEncoder().encode("%PDF-1.7")
const NEXT_PDF = new TextEncoder().encode("%PDF-2.0")
const FAILURE = "the Typst engine stayed busy with other documents. Try again shortly"
const UNKNOWN = "unknown variable: nowhere"
const HINT = "check the name"
const FILES = [OTHER, PATH]
const NO_PLACE = { file: null, line: null, column: null, end_line: null, end_column: null }

function diagnostic(fields: Partial<TypstDiagnostic> = {}): TypstDiagnostic {
  return { file: PATH, line: 3, column: 2, end_line: 3, end_column: 9, message: UNKNOWN, hints: [], trace: [], severity: "error", ...fields }
}

const compiled = (reply: TypstReply) => ({ type: "compiled" as const, reply })
const good = compiled({ pdf: PDF, pages: 2, files: FILES, diagnostics: [] })
const broken = compiled({ pdf: null, pages: 0, files: FILES, diagnostics: [diagnostic()] })

function body(head: unknown, pdf = new Uint8Array()) {
  const encoded = new TextEncoder().encode(JSON.stringify(head))
  const bytes = new Uint8Array(encoded.length + pdf.length)
  bytes.set(encoded)
  bytes.set(pdf, encoded.length)
  return { bytes, head: String(encoded.length) }
}

test("a compile that fails keeps the last PDF and says it is stale", () => {
  const shown = typstPreviewed(typstPreviewed(NO_PREVIEW, { type: "started" }), good)
  const failed = typstPreviewed(typstPreviewed(shown, { type: "started" }), broken)
  expect(failed).toEqual({ pdf: PDF, pages: 2, files: FILES, diagnostics: [diagnostic()], compiling: false, error: null, stale: true })
})

test("a compile that works replaces the PDF and clears the problems", () => {
  const failed = typstPreviewed(typstPreviewed(NO_PREVIEW, good), broken)
  const fixed = typstPreviewed(failed, compiled({ pdf: NEXT_PDF, pages: 1, files: [PATH], diagnostics: [] }))
  expect(fixed).toEqual({ ...NO_PREVIEW, pdf: NEXT_PDF, pages: 1, files: [PATH] })
})

test("a refused compile keeps the PDF and the problems, and names why", () => {
  const failed = typstPreviewed(typstPreviewed(typstPreviewed(NO_PREVIEW, good), broken), { type: "failed", message: FAILURE })
  expect(failed).toMatchObject({ pdf: PDF, diagnostics: [diagnostic()], error: FAILURE, stale: true, compiling: false })
})

test("a compile another preview replaced stops compiling and marks the PDF stale", () => {
  const shown = typstPreviewed(NO_PREVIEW, good)
  expect(typstPreviewed(typstPreviewed(shown, { type: "started" }), { type: "superseded" })).toEqual({ ...shown, stale: true })
})

test("a first compile that fails shows no PDF and is not stale", () => {
  expect(typstPreviewed(NO_PREVIEW, broken)).toMatchObject({ pdf: null, stale: false, diagnostics: [diagnostic()] })
})

test("problems point at this file's lines, counting columns in characters as UTF-16 units", () => {
  const text = "= Report\r\n\n😀 #nowhere\n"
  const problems = typstProblems([diagnostic({ line: 3, column: 3, end_line: 3, end_column: 11, hints: [HINT] })], PATH, text)
  expect(problems).toEqual([{ range: { start: { line: 2, character: 3 }, end: { line: 2, character: 11 } }, severity: "error", message: `${UNKNOWN}\nHint: ${HINT}` }])
})

test("a place past an astral character moves by its two UTF-16 units", () => {
  expect(editorPlace("😀😀 x\n")(1, 4)).toEqual({ line: 0, character: 5 })
})

test("problems of other files and of no place are left out", () => {
  expect(typstProblems([diagnostic({ file: OTHER }), diagnostic(NO_PLACE)], PATH, "")).toEqual([])
})

test("only places in worktree files the compile read can be opened", () => {
  const places = [diagnostic(), diagnostic({ file: OTHER }), diagnostic({ file: PACKAGE_FILE }), diagnostic({ file: "unread.typ" }), diagnostic(NO_PLACE)]
  expect(places.map(place => inWorktree(place, FILES))).toEqual([true, true, false, false, false])
})

test.each([
  ["another file the compile read", true, { all: false, paths: new Set([OTHER]) }],
  ["every file", true, { all: true, paths: new Set<string>() }],
  ["only the main file, which its version covers", false, { all: false, paths: new Set([PATH]) }],
  ["a file the compile never read", false, { all: false, paths: new Set(["notes.md"]) }],
])("a change to %s recompiles: %p", (_, recompiles, changed) => {
  expect(includedChanged(FILES, PATH, changed)).toBe(recompiles)
})

test("a reply body holds the head, then the PDF", () => {
  const head = { pages: 2, files: FILES, diagnostics: [diagnostic({ trace: [`${PATH}:9`] })] }
  const { bytes, head: length } = body(head, PDF)
  expect(typstReply(bytes, length)).toEqual({ ...head, pdf: PDF })
})

test("a reply body with only a head has no PDF, and parses null places", () => {
  const head = { pages: 0, files: [], diagnostics: [diagnostic(NO_PLACE)] }
  const { bytes, head: length } = body(head)
  expect(typstReply(bytes, length)).toEqual({ ...head, pdf: null })
})

test.each([["missing", null], ["empty", ""], ["not a number", "12a"], ["past the body", "999"]])("a reply whose head length is %s is refused", (_, length) => {
  expect(() => typstReply(body({ pages: 0, files: [], diagnostics: [] }).bytes, length)).toThrow(BAD_HEAD)
})

test("only .typ files have a Typst preview", () => {
  expect([PATH, "Notes.TYP", "report.typst", "report.typ.md"].map(isTypst)).toEqual([true, true, false, false])
})
