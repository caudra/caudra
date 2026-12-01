import { expect, test } from "bun:test"

import { NO_PREVIEW, isTypst, typstPreviewSchema, typstPreviewed, typstProblems, type TypstDiagnostic, type TypstReply } from "@/workbench/typst"

const PATH = "report.typ"
const OTHER = "chapters/intro.typ"
const PDF = "JVBERi0xLjc="
const NEXT_PDF = "JVBERi0yLjA="
const FAILURE = "the Typst engine stayed busy with other documents. Try again shortly"
const UNKNOWN = "unknown variable: nowhere"
const HINT = "check the name"

function diagnostic(fields: Partial<TypstDiagnostic> = {}): TypstDiagnostic {
  return { file: PATH, line: 3, column: 2, end_line: 3, end_column: 9, message: UNKNOWN, hints: [], severity: "error", ...fields }
}

const compiled = (reply: TypstReply) => ({ type: "compiled" as const, reply })
const good = compiled({ pdf: PDF, pages: 2, diagnostics: [] })
const broken = compiled({ pdf: null, pages: 0, diagnostics: [diagnostic()] })

test("a compile that fails keeps the last PDF and says it is stale", () => {
  const shown = typstPreviewed(typstPreviewed(NO_PREVIEW, { type: "started" }), good)
  const failed = typstPreviewed(typstPreviewed(shown, { type: "started" }), broken)
  expect(failed).toEqual({ pdf: PDF, pages: 2, diagnostics: [diagnostic()], compiling: false, error: null, stale: true })
})

test("a compile that works replaces the PDF and clears the problems", () => {
  const failed = typstPreviewed(typstPreviewed(NO_PREVIEW, good), broken)
  const fixed = typstPreviewed(failed, compiled({ pdf: NEXT_PDF, pages: 1, diagnostics: [] }))
  expect(fixed).toEqual({ ...NO_PREVIEW, pdf: NEXT_PDF, pages: 1 })
})

test("a refused compile keeps the PDF and the problems, and names why", () => {
  const failed = typstPreviewed(typstPreviewed(typstPreviewed(NO_PREVIEW, good), broken), { type: "failed", message: FAILURE })
  expect(failed).toMatchObject({ pdf: PDF, diagnostics: [diagnostic()], error: FAILURE, stale: true, compiling: false })
})

test("a compile another preview replaced stops compiling and changes nothing else", () => {
  const shown = typstPreviewed(NO_PREVIEW, good)
  expect(typstPreviewed(typstPreviewed(shown, { type: "started" }), { type: "superseded" })).toEqual(shown)
})

test("a first compile that fails shows no PDF and is not stale", () => {
  expect(typstPreviewed(NO_PREVIEW, broken)).toMatchObject({ pdf: null, stale: false, diagnostics: [diagnostic()] })
})

test("problems point at this file's lines, counting columns in characters as UTF-16 units", () => {
  const text = "= Report\r\n\n😀 #nowhere\n"
  const problems = typstProblems([diagnostic({ line: 3, column: 3, end_line: 3, end_column: 11, hints: [HINT] })], PATH, text)
  expect(problems).toEqual([{ range: { start: { line: 2, character: 3 }, end: { line: 2, character: 11 } }, severity: "error", message: `${UNKNOWN}\nHint: ${HINT}` }])
})

test("problems of other files and of no place are left out", () => {
  expect(typstProblems([diagnostic({ file: OTHER }), diagnostic({ file: null, line: null, column: null, end_line: null, end_column: null })], PATH, "")).toEqual([])
})

test("a reply parses with null places", () => {
  const reply = { pdf: null, pages: 0, diagnostics: [diagnostic({ file: null, line: null, column: null, end_line: null, end_column: null })] }
  expect(typstPreviewSchema.parse(reply)).toEqual(reply)
})

test("only .typ files have a Typst preview", () => {
  expect([PATH, "Notes.TYP", "report.typst", "report.typ.md"].map(isTypst)).toEqual([true, true, false, false])
})
