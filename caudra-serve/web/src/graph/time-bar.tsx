import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react"
import { cn } from "cn"
import { ChevronDownIcon, ClockIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import type { GraphClient } from "@/graph/client"
import type { GraphState } from "@/graph/link"
import type { GraphTarget } from "@/graph/schema"
import { ANY_TIME, BAD_TIME, INCLUDE_PROPOSED, JUMP_TO_BATCH, KNOWN_AS_OF, KNOWN_HINT, NOW, TIME_LABEL, VALID_AT, viewSummary } from "./graph-words"
import { useRead } from "./use-read"

/** A date, or an RFC 3339 date and time with an offset. */
const INSTANT = /^\d{4}-\d{2}-\d{2}(T\d{2}:\d{2}(:\d{2}(\.\d{1,9})?)?(Z|[+-]\d{2}:\d{2}))?$/
const BATCH_PAGE = 200
const CONTROL = "h-8 min-w-0 rounded-md border bg-background px-2 text-xs pointer-coarse:h-11"

type TimeProps = {
  graph: GraphClient
  target: GraphTarget
  scope: string
  state: Pick<GraphState, "valid" | "known" | "proposed">
  update: (patch: Partial<GraphState>) => void
}

/** The view every read takes: the valid time, the time the graph is read as known, a menu that
 * moves that time to when a batch became known, and whether proposals count. Below the tab's
 * `@3xl` width the controls fold behind one button that names the view. */
export function TimeBar({ graph, target, scope, state, update }: TimeProps) {
  const [known, setKnown] = useState(state.known ?? "")
  const [refused, setRefused] = useState(false)
  const [open, setOpen] = useState(false)
  const hint = useId()
  const controls = useId()
  const toggle = useRef<HTMLButtonElement>(null)
  useEffect(() => { setKnown(state.known ?? ""); setRefused(false) }, [state.known])
  const batches = useRead(scope, signal => graph.batches(target, { limit: BATCH_PAGE }, { signal }))
  const commit = () => {
    const text = known.trim()
    if (text === (state.known ?? "")) return
    if (text !== "" && !INSTANT.test(text)) return setRefused(true)
    setRefused(false)
    update({ known: text || undefined })
  }
  const fold = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || !open) return
    event.stopPropagation()
    setOpen(false)
    toggle.current?.focus()
  }
  return <div className="border-b" data-testid="graph-time">
    <Button ref={toggle} size="xs" variant="ghost" className="m-1 max-w-[calc(100%-0.5rem)] justify-start pointer-coarse:min-h-11 @3xl:hidden" aria-expanded={open} aria-controls={controls} onClick={() => setOpen(value => !value)}>
      <ClockIcon aria-hidden /><span className="truncate">{viewSummary(state)}</span><ChevronDownIcon aria-hidden className={cn("transition-transform", open && "rotate-180")} />
    </Button>
    <fieldset id={controls} className={cn("flex-wrap items-center gap-x-3 gap-y-1.5 px-3 py-1.5 text-xs @3xl:flex", open ? "flex" : "hidden")} onKeyDown={fold}>
      <legend className="sr-only">{TIME_LABEL}</legend>
      <label className="flex items-center gap-1">{VALID_AT}
        <input type="date" className={CONTROL} value={state.valid ?? ""} onChange={event => update({ valid: event.target.value || undefined })} />
      </label>
      {state.valid && <Button size="xs" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => update({ valid: undefined })}>{ANY_TIME}</Button>}
      <label className="flex items-center gap-1">{KNOWN_AS_OF}
        <input
          className={`${CONTROL} w-56 font-mono`} value={known} placeholder={NOW} aria-describedby={hint} aria-invalid={refused || undefined} spellCheck={false}
          onChange={event => setKnown(event.target.value)} onBlur={commit} onKeyDown={event => { if (event.key === "Enter") commit() }}
        />
      </label>
      <span id={hint} className="sr-only">{KNOWN_HINT}</span>
      {state.known && <Button size="xs" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => update({ known: undefined })}>{NOW}</Button>}
      {batches.kind === "ready" && batches.data.items.length > 0 && <label className="flex items-center gap-1">
        <span className="sr-only">{JUMP_TO_BATCH}</span>
        <select aria-label={JUMP_TO_BATCH} className={CONTROL} value={batches.data.items.find(batch => batch.last === state.known)?.id ?? ""} onChange={event => {
          const batch = batches.data.items.find(item => item.id === event.target.value)
          if (batch) update({ known: batch.last })
        }}>
          <option value="" disabled>{JUMP_TO_BATCH}</option>
          {batches.data.items.map(batch => <option key={batch.id} value={batch.id}>{`${batch.id} · ${batch.last} · ${batch.records}`}</option>)}
        </select>
      </label>}
      <label className="flex items-center gap-1">
        <input type="checkbox" checked={state.proposed ?? false} onChange={event => update({ proposed: event.target.checked || undefined })} />{INCLUDE_PROPOSED}
      </label>
      {refused && <p role="alert" className="basis-full text-destructive">{BAD_TIME}</p>}
    </fieldset>
  </div>
}
