import type { ReactNode } from "react"
import { ExternalLinkIcon } from "lucide-react"

import { Sticky } from "#web/components/surfaces/sticky"
import type { GraphClient } from "@/graph/client"
import { claimValue, confidenceOf, field, fields, plainText, quoteOf, validInterval, webAddress, type ClaimEvidence, type EvidenceItem } from "@/graph/evidence"
import { nodeName, propName, typeName } from "@/graph/focus"
import type { GraphTarget, Outline, View } from "@/graph/schema"
import {
  BATCH, CLAIMS, CONFIDENCE, CONTRADICTED_BY, CONTRADICTS, EVIDENCE, FACTS, LINK_EVIDENCE, NO_EVIDENCE, NOT_AT_VIEW, NOTES, OPENS_SOURCE, PICK_EVIDENCE,
  PUBLISHED, RECEIVED, RECORDED, SOURCE, SUPERSEDED_BY, SUPERSEDES, VALID,
} from "./graph-words"
import { useRead } from "./use-read"

const EVIDENCE_PAGE = 100
type Record = { [key: string]: unknown }

type EvidenceProps = {
  graph: GraphClient
  target: GraphTarget
  view: View
  scope: string
  outline: Outline | null
  id: string | undefined
  /** Shows the record `id` names, as a link in a claim or a contradiction asks. */
  show: (id: string) => void
}

/** What the view knows of record `id`: its facts, the claims behind them with their state, valid
 * time, receipt and source, the quotes on a link, and notes. Every string comes from the file, so
 * it shows as plain text, and only an http or https source address becomes a link. */
export function EvidencePane({ graph, target, view, scope, outline, id, show }: EvidenceProps) {
  const key = id === undefined ? null : JSON.stringify([scope, id])
  const records = useRead(key, signal => graph.records(target, [id!], view, { signal }))
  const evidence = useRead(key, signal => graph.evidence(target, { ids: [id!], view, window: { limit: EVIDENCE_PAGE } }, { signal }))
  const record = records.kind === "ready" ? records.data.page.items[0] : undefined
  const object = record?.record.kind === "object"
  const facts = useRead(key && object ? key : null, signal => graph.facts(target, id!, view, { signal }))
  const ends = record?.record.kind === "link" ? [field(record.record, "from"), field(record.record, "to")].filter(end => end !== null) : []
  const named = useRead(key && ends.length ? `${key}:ends` : null, signal => graph.records(target, ends, view, { signal }))
  const names = new Map(named.kind === "ready" ? named.data.page.items.map(item => [item.record.id, nodeName({ id: item.record.id, label: field(item.record, "label") })]) : [])
  if (id === undefined) return <p className="wb-empty">{PICK_EVIDENCE}</p>
  const items = evidence.kind === "ready" ? evidence.data.items : []
  const claims = items.filter((item): item is ClaimEvidence => item.from === "claim")
  const quotes = items.filter((item): item is Extract<EvidenceItem, { from: "link" }> => item.from === "link")
  const notes = items.filter((item): item is Extract<EvidenceItem, { from: "note" }> => item.from === "note")
  const failed = [records, evidence, facts].find(read => read.kind === "failed")
  return <section aria-labelledby="graph-evidence-title" className="space-y-3 p-3 text-sm" data-testid="graph-evidence">
    <h2 id="graph-evidence-title" className="text-xs font-medium text-muted-foreground uppercase">{EVIDENCE}</h2>
    {failed?.kind === "failed" && <p role="alert" className="wb-error">{failed.error}</p>}
    {records.kind === "ready" && !record && <p>{NOT_AT_VIEW}</p>}
    {record && <Heading record={record.record} status={record.status} outline={outline} name={end => names.get(end) ?? end} />}
    {facts.kind === "ready" && facts.data.items.length > 0 && <Part title={FACTS}>
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1">
        {facts.data.items.map(fact => <div key={fact.predicate} className="contents">
          <dt className="text-muted-foreground">{propName(outline, fact.predicate)}</dt>
          <dd className="break-words">{fact.values.map(value => value.object ?? plainText(value.value)).join(", ")}</dd>
        </div>)}
      </dl>
    </Part>}
    {claims.length > 0 && <Part title={`${CLAIMS} (${claims.length})`}>
      <ol className="space-y-2">{claims.map(claim => <li key={claim.claim.id}><Claim item={claim} outline={outline} show={show} /></li>)}</ol>
    </Part>}
    {quotes.length > 0 && <Part title={`${LINK_EVIDENCE} (${quotes.length})`}>
      <ol className="space-y-2">{quotes.map((quote, index) => <li key={index} className="rounded-md border p-2">
        <Quote record={quote.entry} />
        <SourceLine source={quote.source} />
        {field(quote.entry, "note") && <p className="mt-1 text-xs text-muted-foreground">{field(quote.entry, "note")}</p>}
      </li>)}</ol>
    </Part>}
    {notes.length > 0 && <Part title={`${NOTES} (${notes.length})`}>
      <ol className="space-y-2">{notes.map(note => <li key={note.note.id} className="rounded-md border p-2">
        <p className="whitespace-pre-wrap break-words">{field(note.note, "body")}</p>
        <p className="mt-1 text-xs text-muted-foreground">{[field(note.note, "author"), field(note.note, "recorded_at")].filter(Boolean).join(" · ")}</p>
      </li>)}</ol>
    </Part>}
    {evidence.kind === "ready" && items.length === 0 && <p className="text-muted-foreground">{NO_EVIDENCE}</p>}
    {evidence.kind === "ready" && evidence.data.truncated && <p className="text-xs text-muted-foreground">{`${items.length} of ${evidence.data.total}`}</p>}
  </section>
}

function Part({ title, children }: { title: string; children: ReactNode }) {
  return <section className="space-y-1.5">
    <Sticky className="-mx-3 -mt-1 mb-0.5 px-3 py-1"><h3 className="text-xs font-medium text-muted-foreground uppercase">{title}</h3></Sticky>
    {children}
  </section>
}

function Heading({ record, status, outline, name }: { record: Record & { id: string; kind: string }; status: string | null; outline: Outline | null; name: (id: string) => string }) {
  const types = record.kind === "link" ? [field(record, "type") ?? ""] : fields(record, "types")
  return <div className="space-y-0.5">
    <p className="text-xs text-muted-foreground">{types.map(type => typeName(outline, type)).join(", ")}</p>
    <p className="text-base font-semibold break-words">{record.kind === "link" ? `${name(field(record, "from") ?? "")} → ${name(field(record, "to") ?? "")}` : nodeName({ id: record.id, label: field(record, "label") })}</p>
    <p className="font-mono text-xs break-all text-muted-foreground">{record.id}{status ? ` · ${status}` : ""}</p>
    {validInterval(record) && <p className="text-xs">{VALID} {validInterval(record)}</p>}
    <p className="text-xs text-muted-foreground">{RECORDED} {[field(record, "recorded_at"), field(record, "recorded_by")].filter(Boolean).join(" · ")}</p>
  </div>
}

function Claim({ item, outline, show }: { item: ClaimEvidence; outline: Outline | null; show: (id: string) => void }) {
  const { claim } = item
  const references = (title: string, ids: readonly string[]) => ids.length > 0 && <>
    <dt className="text-muted-foreground">{title}</dt>
    <dd className="flex flex-wrap gap-1">{ids.map(id => <button key={id} type="button" className="font-mono underline underline-offset-2" onClick={() => show(id)}>{id}</button>)}</dd>
  </>
  const confidence = confidenceOf(claim)
  return <article className="rounded-md border p-2" aria-label={`${propName(outline, field(claim, "predicate") ?? "")} ${claimValue(claim)}`}>
    <div className="flex flex-wrap items-baseline gap-2">
      <span className="font-semibold break-words">{claimValue(claim)}</span>
      <span className="rounded-full border px-1.5 text-xs">{item.state}</span>
      <span className="ml-auto font-mono text-xs text-muted-foreground">{claim.id}</span>
    </div>
    <p className="text-xs text-muted-foreground">{propName(outline, field(claim, "predicate") ?? "")}</p>
    <dl className="mt-1 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-0.5 text-xs">
      {validInterval(claim) && <><dt className="text-muted-foreground">{VALID}</dt><dd>{validInterval(claim)}</dd></>}
      <dt className="text-muted-foreground">{RECEIVED}</dt>
      <dd className="break-words">{[item.received_at ?? field(claim, "recorded_at"), field(claim, "recorded_by")].filter(Boolean).join(" · ")}</dd>
      {field(claim, "batch") && <><dt className="text-muted-foreground">{BATCH}</dt><dd className="font-mono break-all">{field(claim, "batch")}</dd></>}
      {confidence && <><dt className="text-muted-foreground">{CONFIDENCE}</dt><dd>{confidence}</dd></>}
      {references(SUPERSEDES, fields(claim, "supersedes"))}
      {references(SUPERSEDED_BY, item.superseded_by)}
      {references(CONTRADICTS, fields(claim, "contradicts"))}
      {references(CONTRADICTED_BY, item.contradicted_by)}
    </dl>
    <Quote record={claim} />
    <SourceLine source={item.source} />
  </article>
}

function Quote({ record }: { record: Record }) {
  const quote = quoteOf(record)
  if (!quote) return null
  return <blockquote className="mt-1 border-l-2 pl-2 text-xs whitespace-pre-wrap break-words">
    {quote.prefix && <span className="text-muted-foreground">{quote.prefix}</span>}
    <q className="font-medium">{quote.exact}</q>
    {quote.suffix && <span className="text-muted-foreground">{quote.suffix}</span>}
    {quote.anchor && <span className="block text-muted-foreground">{quote.anchor}</span>}
  </blockquote>
}

function SourceLine({ source }: { source: Record | null }) {
  if (!source) return null
  const title = field(source, "title") ?? field(source, "url") ?? field(source, "id") ?? ""
  const url = webAddress(source.url)
  const published = field(source, "published_at")
  return <p className="mt-1 text-xs break-words">
    <span className="text-muted-foreground">{SOURCE} </span>
    {url ? <a href={url} target="_blank" rel="noopener noreferrer" className="underline underline-offset-2" title={OPENS_SOURCE}>{title}<ExternalLinkIcon aria-hidden className="ml-0.5 inline size-3" /></a> : title}
    {published && <span className="text-muted-foreground"> · {PUBLISHED} {published}</span>}
  </p>
}
