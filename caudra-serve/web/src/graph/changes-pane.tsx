import { useEffect, useState } from "react"

import { Button } from "#web/components/ui/button"
import type { GraphClient } from "@/graph/client"
import { plainText } from "@/graph/evidence"
import { propName } from "@/graph/focus"
import type { Changes, Outline, Revisions } from "@/graph/schema"
import {
  CHANGES_LABEL, COMPARE, counted, LOAD_MORE, NEEDS_REPOSITORY, NEWER, NO_CHANGES, OLDER, OPS, TRY_AGAIN, WORKING_TREE,
} from "./graph-words"
import { revisionName } from "./revision-picker"
import { useRead } from "./use-read"

const CHANGES_PAGE = 100
const CONTROL = "h-8 min-w-0 max-w-full rounded-md border bg-background px-2 text-xs pointer-coarse:h-11"
const PROPS_FIELD = "props"
const OP_TONES = { added: "text-(--git-added)", removed: "text-destructive", changed: "text-(--git-modified)" } as const

type Change = Changes["records"]["items"][number]
type Version = NonNullable<Change["old"]>
type FieldDiff = Change["fields"][number]

type ChangesProps = {
  graph: GraphClient
  path: string
  scope: string
  outline: Outline | null
  revisions: Revisions | null
  /** The newer side: the revision the tab reads, the working tree when absent. */
  newer: string | undefined
  older: string | undefined
  setOlder: (revision: string | undefined) => void
}

/** The older version of the newer one's file that differs from it: the next commit down the
 * history that wrote other bytes. */
export function defaultOlder(revisions: Revisions, newer: string | undefined): string | undefined {
  const index = newer === undefined ? -1 : revisions.revisions.findIndex(entry => entry.commit.id === newer)
  const sha = newer === undefined ? revisions.working?.sha256 : revisions.revisions[index]?.sha256
  return revisions.revisions.slice(index + 1).find(entry => entry.sha256 !== sha)?.commit.id
}

/** What changed between two versions of the graph, record by record, with each field's old and new
 * value and each side's own labels and link ends. */
export function ChangesPane({ graph, path, scope, outline, revisions, newer, older, setOlder }: ChangesProps) {
  const base = older ?? (revisions ? defaultOlder(revisions, newer) : undefined)
  const [offset, setOffset] = useState(0)
  const [nonce, setNonce] = useState(0)
  const key = base === undefined ? null : JSON.stringify([scope, base, newer, nonce])
  const read = useRead(key && `${key}#${offset}`, signal => graph.diff({ path, old: base, ...newer === undefined ? {} : { new: newer }, window: { limit: CHANGES_PAGE, offset } }, { signal }))
  const [kept, setKept] = useState<{ key: string | null; items: Change[] }>({ key: null, items: [] })
  useEffect(() => setOffset(0), [key])
  useEffect(() => {
    if (read.kind !== "ready") return
    setKept(current => ({ key, items: [...current.key === key && offset > 0 ? current.items : [], ...read.data.records.items] }))
  }, [read])
  if (revisions && revisions.revisions.length === 0) return <p className="wb-empty">{NEEDS_REPOSITORY}</p>
  const answer = read.kind === "ready" ? read.data : null
  const items = kept.key === key ? kept.items : []
  return <section aria-label={CHANGES_LABEL} className="flex min-h-0 flex-1 flex-col" data-testid="graph-changes">
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2 text-xs">
      <span className="font-medium">{COMPARE}</span>
      <label className="flex min-w-0 items-center gap-1">{OLDER}
        <select className={CONTROL} value={base ?? ""} onChange={event => setOlder(event.target.value || undefined)}>
          {revisions?.revisions.map(entry => <option key={entry.commit.id} value={entry.commit.id}>{revisionName(entry)}</option>)}
        </select>
      </label>
      <span className="min-w-0 truncate">{NEWER} {newer === undefined ? WORKING_TREE : revisions?.revisions.find(entry => entry.commit.id === newer) ? revisionName(revisions.revisions.find(entry => entry.commit.id === newer)!) : newer.slice(0, 7)}</span>
      {answer && <span role="status" className="ml-auto text-muted-foreground">{[`${OPS.added} ${answer.added}`, `${OPS.removed} ${answer.removed}`, `${OPS.changed} ${answer.changed}`].join(", ")}</span>}
    </div>
    <div className="min-h-0 flex-1 overflow-y-auto p-3 text-sm">
      {read.kind === "failed" && <div role="alert" className="wb-error">{read.error} <Button size="xs" variant="outline" onClick={() => setNonce(value => value + 1)}>{TRY_AGAIN}</Button></div>}
      {answer && answer.manifest.length > 0 && <FieldList fields={answer.manifest} outline={outline} />}
      {answer && answer.records.total === 0 && answer.manifest.length === 0 && <p className="text-muted-foreground">{NO_CHANGES}</p>}
      <ol className="space-y-2">{items.map(change => <li key={change.id}><ChangeCard change={change} outline={outline} /></li>)}</ol>
      {answer && items.length < answer.records.total && <Button size="sm" variant="outline" className="mt-2 pointer-coarse:min-h-11" onClick={() => setOffset(items.length)}>{LOAD_MORE}</Button>}
    </div>
  </section>
}

function sideText(version: Version): string {
  const ends = version.from || version.to ? ` (${version.from?.label ?? version.from?.id ?? "?"} → ${version.to?.label ?? version.to?.id ?? "?"})` : ""
  const type = version.link_type ? `${version.link_type.label ?? version.link_type.id} ` : ""
  return `${type}${version.label}${ends}`
}

function ChangeCard({ change, outline }: { change: Change; outline: Outline | null }) {
  const sides = [change.old, change.new].filter(side => side !== null)
  const differs = change.old && change.new && sideText(change.old) !== sideText(change.new)
  return <article className="rounded-md border p-2" aria-label={`${OPS[change.op]} ${change.kind} ${change.id}`}>
    <div className="flex flex-wrap items-baseline gap-2">
      <span className={`text-xs font-medium ${OP_TONES[change.op]}`}>{OPS[change.op]}</span>
      <span className="text-xs text-muted-foreground">{change.kind}</span>
      <span className="ml-auto font-mono text-xs text-muted-foreground">{change.id}</span>
    </div>
    <p className="break-words">{differs ? `${sideText(change.old!)} → ${sideText(change.new!)}` : sides[0] ? sideText(sides[0]) : change.id}</p>
    {change.affects !== null && <p className="text-xs text-muted-foreground">{counted(change.affects, "record", "records")}</p>}
    {change.fields.length > 0 && <FieldList fields={change.fields} outline={outline} />}
  </article>
}

/** A field's path, with each prop it passes through by the label the schema gives it. */
function fieldPath(path: readonly string[], outline: Outline | null): string {
  return path.map((part, index) => (path[index - 1] === PROPS_FIELD ? propName(outline, part) : part)).join(".")
}

function FieldList({ fields, outline }: { fields: readonly FieldDiff[]; outline: Outline | null }) {
  return <dl className="mt-1 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-0.5 font-mono text-xs">
    {fields.map((diff, index) => <div key={index} className="contents">
      <dt className="text-muted-foreground">{fieldPath(diff.path, outline)}</dt>
      <dd className="break-words">{diff.op === "value" ? `${plainText(diff.old)} → ${plainText(diff.new)}` : `${diff.op === "set_added" ? "+" : "−"} ${plainText(diff.op === "set_added" ? diff.new : diff.old)}`}</dd>
    </div>)}
  </dl>
}
