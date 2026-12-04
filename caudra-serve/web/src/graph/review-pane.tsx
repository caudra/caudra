import { useState } from "react"

import { Button } from "#web/components/ui/button"
import { errorMessage } from "@/lib/error-message"
import type { GraphClient } from "@/graph/client"
import { claimValue, field, plainText } from "@/graph/evidence"
import { nodeName } from "@/graph/focus"
import type { QueueEntry, Revisions, Verdict } from "@/graph/schema"
import {
  NAMESAKES, NO_PROPOSALS, PROPOSED_BY, QUOTED_FROM, REVIEW_LABEL, REVIEW_WORKING_TREE, SUGGESTED, suggestionText, TRY_AGAIN, VERDICT_NAMES, waitingText, WHY,
} from "./graph-words"
import { useRead } from "./use-read"

const QUEUE_PAGE = 100
const DECIDED: readonly Verdict[] = ["accept", "reject", "dispute"]

type ReviewProps = {
  graph: GraphClient
  path: string
  scope: string
  revisions: Revisions | null
  /** The revision the tab reads. Reviews change only the working tree's file. */
  revision: string | undefined
  /** Reads the graph again after a review wrote it. */
  reviewed: () => void
  show: (id: string) => void
}

/** The versions a review wrote: `from`, the working tree's version as last read, became `to`. */
type Wrote = { from: string; to: string }

/** Each record waiting for review, with what it says, who proposed it and why, its quote, other
 * objects with its name, and what a decision model suggested. Accept, Reject and Dispute each write
 * a review to the working tree's file. Nothing is decided without a click. */
export function ReviewPane({ graph, path, scope, revisions, revision, reviewed, show }: ReviewProps) {
  const [nonce, setNonce] = useState(0)
  const [wrote, setWrote] = useState<Wrote | null>(null)
  const [busy, setBusy] = useState(false)
  const [failure, setFailure] = useState<string | null>(null)
  const queue = useRead(JSON.stringify([scope, nonce]), signal => graph.queue({ path }, { window: { limit: QUEUE_PAGE } }, { signal }))
  const working = revisions?.working?.sha256
  const base = wrote && wrote.from === working ? wrote.to : working
  const decide = async (target: string, verdict: Verdict) => {
    if (!base || !working) return
    setBusy(true)
    setFailure(null)
    try {
      const answer = await graph.review(path, base, [{ target, verdict }])
      setWrote({ from: working, to: answer.sha256 })
      reviewed()
    } catch (error) {
      setFailure(errorMessage(error))
    } finally {
      setBusy(false)
    }
  }
  const answer = queue.kind === "ready" ? queue.data : null
  const editable = revision === undefined && base !== undefined
  return <section aria-label={REVIEW_LABEL} className="flex min-h-0 flex-1 flex-col" data-testid="graph-review">
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2 text-xs">
      {answer && <span role="status" className="text-muted-foreground">{waitingText(answer.counts)}</span>}
      {revision !== undefined && <span className="text-muted-foreground">{REVIEW_WORKING_TREE}</span>}
    </div>
    <div className="min-h-0 flex-1 overflow-y-auto p-3 text-sm">
      {queue.kind === "failed" && <div role="alert" className="wb-error">{queue.error} <Button size="xs" variant="outline" onClick={() => setNonce(value => value + 1)}>{TRY_AGAIN}</Button></div>}
      {failure && <div role="alert" className="wb-error">{failure}</div>}
      {answer && answer.page.total === 0 && <p className="text-muted-foreground">{NO_PROPOSALS}</p>}
      <ol className="space-y-2">
        {answer?.page.items.map(entry => <li key={entry.target}>
          <EntryCard entry={entry} show={show} decide={editable && !busy ? verdict => void decide(entry.target, verdict) : null} />
        </li>)}
      </ol>
    </div>
  </section>
}

/** What the record says in one line: an object's label, a link's ends and type, a claim's subject,
 * predicate and value. */
function said(entry: QueueEntry): string {
  const predicate = entry.predicate ? nodeName(entry.predicate) : ""
  const [first, second] = entry.ends.map(nodeName)
  if (entry.kind === "link") return `${first ?? field(entry.record, "from")} —${predicate}→ ${second ?? field(entry.record, "to")}`
  if (entry.kind === "claim") return `${first ?? field(entry.record, "subject")} ${predicate} ${claimValue(entry.record)}`
  return field(entry.record, "label") ?? entry.target
}

type EntryProps = {
  entry: QueueEntry
  show: (id: string) => void
  /** Writes a review with `verdict`, or null while no review can be written. */
  decide: ((verdict: Verdict) => void) | null
}

function EntryCard({ entry, show, decide }: EntryProps) {
  const source = entry.source ? field(entry.source, "title") ?? entry.source.id : null
  return <article className="rounded-md border p-2" aria-label={`${entry.kind} ${entry.target}`}>
    <div className="flex flex-wrap items-baseline gap-2">
      <span className="text-xs text-muted-foreground">{entry.kind}</span>
      <button type="button" className="ml-auto font-mono text-xs text-muted-foreground hover:underline" onClick={() => show(entry.target)}>{entry.target}</button>
    </div>
    <p className="break-words">{said(entry)}</p>
    <dl className="mt-1 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-0.5 text-xs">
      {entry.proposed_by && <Row term={PROPOSED_BY} detail={[entry.proposed_by, entry.proposed_at].filter(Boolean).join(", ")} />}
      {entry.reason && <Row term={WHY} detail={entry.reason} />}
      {entry.quote && <Row term={source ? `${QUOTED_FROM} ${source}` : QUOTED_FROM} detail={`“${entry.quote}”`} />}
      {entry.namesakes.length > 0 && <Row term={NAMESAKES} detail={entry.namesakes.map(node => `${nodeName(node)} (${node.id})`).join(", ")} />}
      {entry.suggestion && <Row term={SUGGESTED} detail={suggestionText(entry.suggestion)} />}
    </dl>
    <div className="mt-2 flex flex-wrap gap-1">
      {DECIDED.map(verdict => <Button key={verdict} size="xs" variant={entry.suggestion?.verdict === verdict ? "default" : "outline"} className="pointer-coarse:min-h-11" disabled={!decide} onClick={() => decide?.(verdict)}>
        {VERDICT_NAMES[verdict]}
      </Button>)}
    </div>
  </article>
}

function Row({ term, detail }: { term: string; detail: string }) {
  return <div className="contents">
    <dt className="text-muted-foreground">{term}</dt>
    <dd className="break-words">{plainText(detail)}</dd>
  </div>
}
