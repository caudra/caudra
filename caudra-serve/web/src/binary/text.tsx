import { lazy, Suspense, useEffect, useId, useState } from "react"

import { workerAnswer } from "#web/lib/worker-answer"
import { errorMessage } from "@/lib/error-message"
import { ENCODING_LABELS, ENCODINGS, type Encoding } from "./encoding"
import { PANE, SIDES, type BinarySideName, type BinarySource } from "./source"
import { NOT_COMPARED_AS_TEXT, TEXT_DEADLINE_MS, TEXT_TOO_LONG, type TextAnswer, type TextRequest } from "./text-diff"

const DiffView = lazy(() => import("#web/diff/view"))

export const ENCODING = "Encoding"
export const READING = "Reading the bytes…"
const NOTE = "px-3 py-6 text-center text-xs"
const EMPTY = new Uint8Array()

type Read = Partial<Record<BinarySideName, Uint8Array>>

/** A choice among the encodings bytes can be read as text in. */
export function EncodingPicker({ value, onChange }: { value: Encoding; onChange: (encoding: Encoding) => void }) {
  const id = useId()
  return <span className="flex items-center gap-2 text-xs">
    <label htmlFor={id} className="text-muted-foreground">{ENCODING}</label>
    <select id={id} value={value} onChange={event => onChange(event.target.value as Encoding)} className="min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
      {ENCODINGS.map(encoding => <option key={encoding} value={encoding}>{ENCODING_LABELS[encoding]}</option>)}
    </select>
  </span>
}

/** What the text worker answers `request`, ended once it answers, `signal` aborts, or
 * `TEXT_DEADLINE_MS` passes. */
export function textAnswer(worker: Worker, request: TextRequest, signal: AbortSignal): Promise<TextAnswer> {
  return workerAnswer<TextAnswer>(worker, request, signal, TEXT_DEADLINE_MS, TEXT_TOO_LONG, NOT_COMPARED_AS_TEXT)
}

/** Both sides of a binary diff decoded as text and compared line by line, read-only, off the
 * page's thread. The encoding starts as the one the new side, or the old where there is no new,
 * looks like. */
export function BinaryText({ source }: { source: BinarySource }) {
  const [read, setRead] = useState<Read | null>(null)
  const [error, setError] = useState("")
  const [chosen, setChosen] = useState<Encoding | null>(null)
  const [answer, setAnswer] = useState<TextAnswer | null>(null)
  useEffect(() => {
    setRead(null)
    setError("")
    setChosen(null)
    const controller = new AbortController()
    const { signal } = controller
    Promise.all(SIDES.map(async side => {
      const size = source.side(side)?.size
      return [side, size == null ? undefined : size ? await source.read!(side, 0, size, signal) : EMPTY] as const
    })).then(
      sides => { if (!signal.aborted) setRead(Object.fromEntries(sides)) },
      problem => { if (!signal.aborted) setError(errorMessage(problem)) },
    )
    return () => controller.abort()
  }, [source])
  useEffect(() => {
    setAnswer(null)
    if (!read) return
    const controller = new AbortController()
    const { signal } = controller
    textAnswer(new Worker(new URL("./text.worker.ts", import.meta.url), { type: "module" }), { old: read.old ?? null, next: read.new ?? null, encoding: chosen }, signal).then(
      found => { if (!signal.aborted) setAnswer(found) },
      problem => { if (!signal.aborted) setError(errorMessage(problem)) },
    )
    return () => controller.abort()
  }, [read, chosen])
  const encoding = chosen ?? answer?.encoding
  return <div className={PANE}>
    <div className="flex flex-wrap items-center gap-2 border-b p-2">{encoding && <EncodingPicker value={encoding} onChange={setChosen} />}</div>
    {error ? <p role="alert" className={`${NOTE} text-destructive`}>{error}</p>
      : !answer ? <p role="status" className={`${NOTE} text-muted-foreground`}>{READING}</p>
      : "refused" in answer ? <p role="alert" className={`${NOTE} text-muted-foreground`}>{answer.refused}</p>
      : <Suspense fallback={<p role="status" className={`${NOTE} text-muted-foreground`}>{READING}</p>}><DiffView path={source.path} old={answer.old} next={answer.next} structure={answer.structure} /></Suspense>}
  </div>
}
