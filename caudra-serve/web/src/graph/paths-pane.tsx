import { Fragment, useState } from "react"
import { XIcon } from "lucide-react"

import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import type { GraphClient } from "@/graph/client"
import { nodeName, typeName } from "@/graph/focus"
import { directionOf, MAX_HOPS, type GraphState } from "@/graph/link"
import { byLength, routeIds, routeNode, type Route } from "@/graph/paths"
import type { Direction, GraphNode, GraphTarget, Hits, Outline, View } from "@/graph/schema"
import {
  AGAINST_LINK, DIRECTION, DIRECTIONS, lengthHeading, MAX_HOPS_LABEL, noPaths, PATH_FROM, PATH_TO, PATHS_FLOOR, PATHS_LABEL, PICK_ENDS, PICK_OBJECT,
  TRY_AGAIN, USE_SELECTION,
} from "./graph-words"
import { GraphSearch } from "./search"
import { shown, useRead } from "./use-read"

const DEFAULT_HOPS = 3
const ROUTE_PAGE = 100
const CONTROL = "h-8 min-w-0 rounded-md border bg-background px-2 text-xs pointer-coarse:h-11"

type PathsProps = {
  graph: GraphClient
  target: GraphTarget
  view: View
  scope: string
  outline: Outline | null
  state: Pick<GraphState, "from" | "to" | "hops" | "direction" | "selected">
  update: (patch: Partial<GraphState>) => void
  search: (text: string, limit: number, signal: AbortSignal) => Promise<Hits>
  /** Selects every object and link of a path. */
  choose: (ids: string[]) => void
}

/** Every path between two objects within a number of hops, grouped by length. Each step names its
 * link and says when the path crosses that link against its direction. */
export function PathsPane({ graph, target, view, scope, outline, state, update, search, choose }: PathsProps) {
  const [nonce, setNonce] = useState(0)
  const hops = state.hops ?? DEFAULT_HOPS
  const direction = directionOf(state)
  const { from, to } = state
  const read = useRead(from && to ? JSON.stringify([scope, from, to, hops, direction, nonce]) : null,
    signal => graph.routes(target, { from: from!, to: to!, max_hops: hops, direction, view, window: { limit: ROUTE_PAGE } }, { signal }))
  const names = useRead(from || to ? JSON.stringify([scope, from, to]) : null, signal => graph.records(target, [from, to].filter(id => id !== undefined), view, { signal }))
  const answer = shown(read)
  const nameOf = (id: string) => {
    const record = names.kind === "ready" ? names.data.page.items.find(item => item.record.id === id)?.record : undefined
    return nodeName({ id, label: typeof record?.label === "string" ? record.label : null })
  }
  const end = (label: string, id: string | undefined, key: "from" | "to", fallback: string | undefined) => <div className="flex min-w-0 flex-1 basis-60 flex-col gap-1">
    <span className="text-xs font-medium">{label}</span>
    {id ? <div className="flex items-center gap-1">
      <span className="min-w-0 flex-1 truncate rounded-md border px-2 py-1">{nameOf(id)}</span>
      <Button size="icon-xs" variant="ghost" className="pointer-coarse:size-11" aria-label={`${label}: ${nameOf(id)}. Clear`} onClick={() => update({ [key]: undefined })}><XIcon /></Button>
    </div> : <div className="flex items-center gap-1">
      <GraphSearch search={search} scope={scope} outline={outline} label={`${label}: ${PICK_OBJECT}`} placeholder={PICK_OBJECT} pick={(node: GraphNode) => update({ [key]: node.id })} />
      {fallback && <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => update({ [key]: fallback })}>{USE_SELECTION}</Button>}
    </div>}
  </div>
  const objects = state.selected.filter(id => id !== from && id !== to)
  return <section aria-label={PATHS_LABEL} className="flex min-h-0 flex-1 flex-col" data-testid="graph-paths">
    <div className="flex flex-wrap items-end gap-2 border-b px-3 py-2 text-sm">
      {end(PATH_FROM, from, "from", objects[0])}
      {end(PATH_TO, to, "to", from ? objects[0] : objects[1])}
      <label className="flex flex-col gap-1 text-xs font-medium">{MAX_HOPS_LABEL}
        <select className={CONTROL} value={hops} onChange={event => update({ hops: Number(event.target.value) })}>
          {Array.from({ length: MAX_HOPS }, (_, index) => index + 1).map(count => <option key={count} value={count}>{count}</option>)}
        </select>
      </label>
      <label className="flex flex-col gap-1 text-xs font-medium">{DIRECTION}
        <select className={CONTROL} value={direction} onChange={event => update({ direction: event.target.value as Direction })}>
          {Object.entries(DIRECTIONS).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
        </select>
      </label>
    </div>
    <div className="min-h-0 flex-1 overflow-y-auto p-3 text-sm [--sticky-inset:-0.75rem]">
      {!(from && to) && <p className="text-muted-foreground">{PICK_ENDS}</p>}
      {read.kind === "failed" && <div role="alert" className="wb-error">{read.error} <Button size="xs" variant="outline" onClick={() => setNonce(value => value + 1)}>{TRY_AGAIN}</Button></div>}
      {answer && answer.lengths.length === 0 && <p className="text-muted-foreground">{noPaths(hops)}</p>}
      {answer && !answer.exact && <p className="mb-2 text-xs text-muted-foreground">{PATHS_FLOOR}</p>}
      {answer && byLength(answer).map(length => <section key={length.hops} className="mb-3" aria-labelledby={`hops-${length.hops}`}>
        <Sticky className="-mx-3 -mt-1 px-3 py-1"><h3 id={`hops-${length.hops}`} className="font-medium">{lengthHeading(length.hops, length.total, answer.exact)}</h3></Sticky>
        <ol className="space-y-1">{length.routes.map((route, index) => <li key={index}>
          <RouteLine route={route} outline={outline} choose={() => choose(routeIds(route))} />
        </li>)}</ol>
      </section>)}
    </div>
  </section>
}

/** One path: its objects in order, each step's link type and id between them, an arrow that
 * points the way the link runs, and a note on a step taken against it. */
function RouteLine({ route, outline, choose }: { route: Route; outline: Outline | null; choose: () => void }) {
  const name = (id: string) => nodeName(routeNode(route, id) ?? { id, label: null })
  return <button type="button" onClick={choose} className="w-full rounded-md border px-2 py-1 text-left text-xs leading-6 hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring">
    <span className="font-medium">{name(route.steps[0]?.start ?? "")}</span>
    {route.steps.map(step => <Fragment key={step.link}>
      <span className="text-muted-foreground" title={step.link}>
        {step.way === "out" ? ` —${typeName(outline, step.link_type)}→ ` : ` ←${typeName(outline, step.link_type)}— `}
        <span className="sr-only">{step.way === "in" ? `(${AGAINST_LINK}, ${step.link})` : `(${step.link})`}</span>
        <span aria-hidden className="font-mono text-[10px]">[{step.link}] </span>
      </span>
      <span className="font-medium">{name(step.end)}</span>
    </Fragment>)}
  </button>
}
