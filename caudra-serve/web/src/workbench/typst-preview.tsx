import { lazy, Suspense, useEffect, useReducer, useRef } from "react"

import { errorMessage } from "@/lib/error-message"
import { WorkbenchError } from "@/workbench/client"
import { NO_PREVIEW, SUPERSEDED_REASON, typstPreviewed, type TypstDiagnostic, type TypstPreview } from "@/workbench/typst"
import type { HostedWorkbench } from "./editors"

const PdfViewer = lazy(() => import("#web/media/pdf-viewer"))
/** How long the preview waits after a save before it compiles, so quick saves compile once. */
const COMPILE_DELAY_MS = 250
const COMPILING = "Compiling…"
const KEPT_PDF = "Showing the last version that compiled."
const NO_PDF = "No PDF yet. The document has not compiled."
const PREVIEW_LABEL = "Typst preview"
const PROBLEMS_LABEL = "Typst problems"

/** The preview of the `.typ` file at `path` while `shown`: compiled again, after a short wait,
 * whenever `version`, the hash of the file on disk, changes. */
export function useTypstPreview(client: HostedWorkbench["client"], path: string, version: string | undefined, shown: boolean): TypstPreview {
  const [preview, dispatch] = useReducer(typstPreviewed, NO_PREVIEW)
  const latest = useRef(0)
  useEffect(() => {
    if (!shown || version === undefined) return
    const timer = setTimeout(() => {
      const run = ++latest.current
      dispatch({ type: "started" })
      client.typst(path).then(
        reply => { if (run === latest.current) dispatch({ type: "compiled", reply }) },
        (error: unknown) => {
          if (run !== latest.current) return
          dispatch(error instanceof WorkbenchError && error.reason === SUPERSEDED_REASON ? { type: "superseded" } : { type: "failed", message: errorMessage(error) })
        },
      )
    }, COMPILE_DELAY_MS)
    return () => clearTimeout(timer)
  }, [client, path, version, shown])
  return preview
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
          <button className="w-full px-3 py-1 text-left hover:bg-muted disabled:hover:bg-transparent" disabled={diagnostic.line === null} onClick={() => reveal(diagnostic)} title={diagnostic.hints.join("\n") || undefined}>
            <span className={diagnostic.severity === "error" ? "text-destructive" : "text-amber-600 dark:text-amber-400"}>{diagnostic.severity}</span>
            {at && <span className="text-muted-foreground"> {at}</span>}
            <span>: {diagnostic.message}</span>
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
