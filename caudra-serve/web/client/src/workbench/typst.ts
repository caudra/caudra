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
  severity: z.enum(["error", "warning"]),
})
/** A Typst preview of a worktree file: the PDF in base64 when the document compiled, its pages,
 * and every error and warning. */
export const typstPreviewSchema = z.object({ pdf: z.string().nullable(), pages: z.number().int().nonnegative(), diagnostics: z.array(typstDiagnosticSchema) })
export type TypstDiagnostic = z.infer<typeof typstDiagnosticSchema>
export type TypstReply = z.infer<typeof typstPreviewSchema>

/** The reason a preview refusal gives when a newer preview of the same file replaced it. */
export const SUPERSEDED_REASON = "superseded"
export const TYPST_EXTENSION = ".typ"

/** A file tab's preview: the last PDF that compiled, kept while later compiles fail; the
 * diagnostics of the latest compile; whether one runs now; and why the latest one gave no answer.
 * `stale` says the PDF is older than the latest compile. */
export type TypstPreview = { pdf: string | null; pages: number; diagnostics: TypstDiagnostic[]; compiling: boolean; error: string | null; stale: boolean }
/** `superseded` is a compile another tab's newer preview of the file replaced. */
export type TypstEvent = { type: "started" } | { type: "compiled"; reply: TypstReply } | { type: "failed"; message: string } | { type: "superseded" }
/** A problem as the editor marks it. */
export type EditorProblem = { range: Range; severity: "error" | "warning"; message: string }

export const NO_PREVIEW: TypstPreview = { pdf: null, pages: 0, diagnostics: [], compiling: false, error: null, stale: false }

export function isTypst(path: string) {
  return path.toLowerCase().endsWith(TYPST_EXTENSION)
}

export function typstPreviewed(state: TypstPreview, event: TypstEvent): TypstPreview {
  switch (event.type) {
    case "started": return { ...state, compiling: true }
    case "superseded": return { ...state, compiling: false }
    case "failed": return { ...state, compiling: false, error: event.message, stale: state.pdf !== null }
    case "compiled": {
      const { pdf, pages, diagnostics } = event.reply
      return pdf === null
        ? { ...state, diagnostics, compiling: false, error: null, stale: state.pdf !== null }
        : { pdf, pages, diagnostics, compiling: false, error: null, stale: false }
    }
  }
}

/** Where each diagnostic of the file at `path` points in `text`, whose lines it counts in
 * characters, as the editor counts them in UTF-16 units. A diagnostic of another file, or of
 * none, is left out. */
export function typstProblems(diagnostics: TypstDiagnostic[], path: string, text: string): EditorProblem[] {
  const lines = text.split(/\r?\n/)
  const at = (line: number, column: number) => {
    const shown = lines[line - 1] ?? ""
    return { line: line - 1, character: Array.from(shown).slice(0, column - 1).join("").length }
  }
  return diagnostics.flatMap(({ file, line, column, end_line, end_column, severity, message, hints }) => file !== path || line === null || column === null ? [] : [{
    range: { start: at(line, column), end: at(end_line ?? line, end_column ?? column) },
    severity,
    message: [message, ...hints.map(hint => `Hint: ${hint}`)].join("\n"),
  }])
}
