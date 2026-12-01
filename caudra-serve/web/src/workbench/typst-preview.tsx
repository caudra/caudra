import { lazy, Suspense, useEffect, useReducer, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import { randomId } from "@/lib/random-id"
import { WorkbenchError } from "@/workbench/client"
import { editorPlace, includedChanged, inWorktree, NO_PREVIEW, SUPERSEDED_REASON, typstPreviewed, type TypstDiagnostic, type TypstPreview } from "@/workbench/typst"
import type { HostedWorkbench } from "./editors"

const PdfViewer = lazy(() => import("#web/media/pdf-viewer"))
/** How long the preview waits after a save before it compiles, so quick saves compile once. */
const COMPILE_DELAY_MS = 250
const COMPILING = "Compiling…"
const KEPT_PDF = "Showing the last version that compiled."
const NO_PDF = "No PDF yet. The document has not compiled."
const PREVIEW_LABEL = "Typst preview"
const PROBLEMS_LABEL = "Typst problems"
const VIA = "Via"

/** The preview of the `.typ` file at `path` while `shown`: compiled again, after a short wait,
 * whenever `version`, the hash of the file on disk, changes, or a change in `workbench`'s
 * latest batch touches another file the last compile read. Each compile stops the one before
 * from this view, while other views of the file compile on their own. */
export function useTypstPreview({ client, workbench: { batch } }: Pick<HostedWorkbench, "client" | "workbench">, path: string, version: string | undefined, shown: boolean): TypstPreview {
  const [preview, dispatch] = useReducer(typstPreviewed, NO_PREVIEW)
  const [viewer] = useState(randomId)
  const [included, setIncluded] = useState(batch.sequence)
  if (included !== batch.sequence && includedChanged(preview.files, path, batch)) setIncluded(batch.sequence)
  useEffect(() => {
    if (!shown || version === undefined) return
    const controller = new AbortController()
    const timer = setTimeout(() => {
      dispatch({ type: "started" })
      client.typst(path, viewer, controller.signal).then(
        reply => { if (!controller.signal.aborted) dispatch({ type: "compiled", reply }) },
        (error: unknown) => {
          if (controller.signal.aborted) return
          dispatch(error instanceof WorkbenchError && error.reason === SUPERSEDED_REASON ? { type: "superseded" } : { type: "failed", message: errorMessage(error) })
        },
      )
    }, COMPILE_DELAY_MS)
    return () => {
      clearTimeout(timer)
      controller.abort()
    }
  }, [client, path, viewer, version, included, shown])
  return preview
}

/** Opens through `open` where `diagnostic`, from a compile that read `files`, points, its Typst
 * column turned into the editor's with the file's text on disk, which an open tab already holds.
 * Does nothing for a place outside the worktree. */
export function typstReveal({ client, workbench }: Pick<HostedWorkbench, "client" | "workbench">, files: string[], diagnostic: TypstDiagnostic, open: (file: string, line: number, column: number) => void) {
  if (!inWorktree(diagnostic, files)) return
  const { file, line, column } = diagnostic
  const snapshot = Object.hasOwn(workbench.documents, file) ? workbench.documents[file].snapshot : null
  const text = snapshot?.kind === "text"
    ? Promise.resolve(snapshot.contents)
    : client.read(file).then(read => read.status === 304 || read.binary ? null : new TextDecoder().decode(read.bytes), () => null)
  void text.then(saved => open(file, line, saved === null ? column ?? 1 : editorPlace(saved)(line, column ?? 1).character + 1))
}

function place(diagnostic: TypstDiagnostic) {
  if (diagnostic.file === null) return null
  return diagnostic.line === null ? diagnostic.file : `${diagnostic.file}:${diagnostic.line}:${diagnostic.column}`
}

/** The PDF of the last compile that worked, and the problems of the latest, each of which
 * `reveal` opens where it points. */
export function TypstPreviewPane({ path, preview, reveal }: { path: string; preview: TypstPreview; reveal: (diagnostic: TypstDiagnostic) => void }) {
  const name = `${path.split("/").pop()?.replace(/\.typ$/i, "") ?? path}.pdf`
  const status = preview.compiling ? COMPILING : preview.stale ? KEPT_PDF : null
  return <section aria-label={PREVIEW_LABEL} className="flex min-h-0 min-w-0 flex-1 flex-col border-t md:border-t-0 md:border-l" data-testid="typst-preview">
    {(status || preview.error) && <div className="shrink-0 border-b px-3 py-1 text-xs text-muted-foreground">
      {status && <p role="status">{status}</p>}
      {preview.error && <p role="alert" className="text-destructive">{preview.error}</p>}
    </div>}
    {preview.diagnostics.length > 0 && <ul aria-label={PROBLEMS_LABEL} className="max-h-40 shrink-0 overflow-auto border-b text-xs">
      {preview.diagnostics.map((diagnostic, index) => {
        const at = place(diagnostic)
        return <li key={index}>
          <button className="w-full px-3 py-1 text-left hover:bg-muted disabled:hover:bg-transparent" disabled={!inWorktree(diagnostic, preview.files)} onClick={() => reveal(diagnostic)} title={diagnostic.hints.join("\n") || undefined}>
            <span className={diagnostic.severity === "error" ? "text-destructive" : "text-amber-600 dark:text-amber-400"}>{diagnostic.severity}</span>
            {at && <span className="text-muted-foreground"> {at}</span>}
            <span>: {diagnostic.message}</span>
            {diagnostic.trace.length > 0 && <span className="block text-muted-foreground">{VIA} {diagnostic.trace.join(", ")}</span>}
            {diagnostic.hints.map(hint => <span key={hint} className="block text-muted-foreground">Hint: {hint}</span>)}
          </button>
        </li>
      })}
    </ul>}
    <div className="flex min-h-0 flex-1 flex-col">
      {preview.pdf === null
        ? <p className="wb-empty">{preview.compiling ? COMPILING : NO_PDF}</p>
        : <Suspense fallback={<p className="wb-empty">{COMPILING}</p>}><PdfViewer item={{ kind: "pdf", title: name, source: null, pages: preview.pages }} data={preview.pdf} keepPage /></Suspense>}
    </div>
  </section>
}
