import { z } from "zod"

import type { Range } from "@/intel/schema"

const place = z.number().int().positive().nullable()
export const typstDiagnosticSchema = z.object({
  file: z.string().nullable(),
  line: place,
  column: place,
  end_line: place,
  end_column: place,
  message: z.string(),
  hints: z.array(z.string()),
  /** The `file:line` places the calls, show rules and imports that led to it passed through, innermost first. */
  trace: z.array(z.string()),
  severity: z.enum(["error", "warning"]),
})
/** What a Typst preview's reply starts with: the document's pages, the project files the compile
 * read, and every error and warning. */
export const typstHeadSchema = z.object({ pages: z.number().int().nonnegative(), files: z.array(z.string()), diagnostics: z.array(typstDiagnosticSchema) })
const typstSourceSchema = z.enum(["builtin", "user", "project"])
export const typstTemplateSchema = z.object({ name: z.string(), description: z.string(), source: typstSourceSchema })
export const typstTemplatesSchema = z.object({ templates: z.array(typstTemplateSchema) })
/** What starting a document from a template would write: where the template comes from, and
 * every file, relative to the worktree. Starting it sends back the plan the person saw. */
export const typstPlanSchema = z.object({ source: typstSourceSchema, files: z.array(z.string()) })
/** What starting a document from a template created, relative to the worktree. */
export const typstCreatedSchema = z.object({ files: z.array(z.string()), main: z.string() })
export type TypstTemplate = z.infer<typeof typstTemplateSchema>
export type TypstSource = z.infer<typeof typstSourceSchema>
export type TypstPlan = z.infer<typeof typstPlanSchema>
export type TypstDiagnostic = z.infer<typeof typstDiagnosticSchema>
/** A Typst preview of a worktree file: its head, and the PDF when the document compiled. */
export type TypstReply = z.infer<typeof typstHeadSchema> & { pdf: Uint8Array<ArrayBuffer> | null }

/** The reply header giving the length in bytes of the JSON head the body starts with. */
export const TYPST_HEAD_HEADER = "x-caudra-typst-head"
/** The reason a preview refusal gives when a newer preview of the same file replaced it. */
export const SUPERSEDED_REASON = "superseded"
/** The reason starting a document gives when its template no longer plans what the person saw. */
export const PLAN_CHANGED_REASON = "plan_changed"
export const TYPST_EXTENSION = ".typ"
export const BAD_HEAD = "The server sent a Typst preview that Caudra could not read"

/** A file tab's preview: the last PDF that compiled, kept while later compiles fail; the
 * diagnostics and files of the latest compile; whether one runs now; and why the latest one gave
 * no answer. `stale` says the PDF is older than the latest compile. */
export type TypstPreview = { pdf: Uint8Array<ArrayBuffer> | null; pages: number; files: string[]; diagnostics: TypstDiagnostic[]; compiling: boolean; error: string | null; stale: boolean }
/** `superseded` is a compile a newer preview from the same view replaced. */
export type TypstEvent = { type: "started" } | { type: "compiled"; reply: TypstReply } | { type: "failed"; message: string } | { type: "superseded" }
/** A problem as the editor marks it. */
export type EditorProblem = { range: Range; severity: "error" | "warning"; message: string }
/** The files a batch of worktree changes touched, or all of them. */
export type ChangedFiles = { all: boolean; paths: ReadonlySet<string> }

export const NO_PREVIEW: TypstPreview = { pdf: null, pages: 0, files: [], diagnostics: [], compiling: false, error: null, stale: false }

export function isTypst(path: string) {
  return path.toLowerCase().endsWith(TYPST_EXTENSION)
}

/** The preview a reply body holds: as many bytes of JSON head as its {@link TYPST_HEAD_HEADER}
 * value `head` says, then the PDF's bytes, if any. */
export function typstReply(body: Uint8Array<ArrayBuffer>, head: string | null): TypstReply {
  const headBytes = head !== null && /^\d+$/.test(head) ? Number(head) : Number.NaN
  if (Number.isNaN(headBytes) || headBytes > body.length) throw new Error(BAD_HEAD)
  const parsed = typstHeadSchema.parse(JSON.parse(new TextDecoder().decode(body.subarray(0, headBytes))))
  return { ...parsed, pdf: headBytes < body.length ? body.subarray(headBytes) : null }
}

export function typstPreviewed(state: TypstPreview, event: TypstEvent): TypstPreview {
  switch (event.type) {
    case "started": return { ...state, compiling: true }
    case "superseded": return { ...state, compiling: false, stale: state.pdf !== null }
    case "failed": return { ...state, compiling: false, error: event.message, stale: state.pdf !== null }
    case "compiled": {
      const { pdf, pages, files, diagnostics } = event.reply
      return pdf === null
        ? { ...state, files, diagnostics, compiling: false, error: null, stale: state.pdf !== null }
        : { pdf, pages, files, diagnostics, compiling: false, error: null, stale: false }
    }
  }
}

/** Whether `changed` touched a file the compile of `main` read, other than `main`, whose own
 * changes its version tells. */
export function includedChanged(files: string[], main: string, changed: ChangedFiles) {
  return changed.all || files.some(file => file !== main && changed.paths.has(file))
}

/** Whether `diagnostic` points at a place in a worktree file the compile read, rather than in a
 * package or at no place. */
export function inWorktree(diagnostic: TypstDiagnostic, files: string[]): diagnostic is TypstDiagnostic & { file: string; line: number } {
  return diagnostic.file !== null && diagnostic.line !== null && files.includes(diagnostic.file)
}

/** Turns a 1-based line and a Typst column, which counts characters, into a place in `text` as
 * the editor counts it: a 0-based line and a UTF-16 offset in it. */
export function editorPlace(text: string) {
  const lines = text.split(/\r?\n/)
  return (line: number, column: number) => ({ line: line - 1, character: Array.from(lines[line - 1] ?? "").slice(0, column - 1).join("").length })
}

/** Where each diagnostic of the file at `path` points in `text`. A diagnostic of another file, or
 * of none, is left out. */
export function typstProblems(diagnostics: TypstDiagnostic[], path: string, text: string): EditorProblem[] {
  const at = editorPlace(text)
  return diagnostics.flatMap(({ file, line, column, end_line, end_column, severity, message, hints }) => file !== path || line === null || column === null ? [] : [{
    range: { start: at(line, column), end: at(end_line ?? line, end_column ?? column) },
    severity,
    message: [message, ...hints.map(hint => `Hint: ${hint}`)].join("\n"),
  }])
}
