import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"
import { ChevronDownIcon, ChevronRightIcon, CrosshairIcon, Maximize2Icon, NetworkIcon, RefreshCwIcon, SearchIcon, SendIcon, XIcon } from "lucide-react"

import { EmptyState } from "#web/components/surfaces/empty-state"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { useReducedMotion } from "#web/hooks/use-reduced-motion"
import { useApp } from "@/store"
import type { Trace } from "@/store/messaging"
import { focusOf, raised, readGraph, routingGraph, senderName, traceGraph, type Caps, type Layer, type MapEdge, type MapGraph, type MapNode, type Tone } from "./map-model"
import type { MapEvents, MapRenderer } from "./map-render"
import {
  canvasLabel, CANVAS_FAILED, CHANGE_MEMBERSHIP, CLOSE_DETAILS, DETAILS_LABEL, EMPTY_ROUTING, FIT, FOCUS_HERE, gone, HIDE_SESSIONS, KIND_NAMES,
  LAYER_NAMES, LAYERS_LABEL, LEGEND_LABEL, LINK, LEGEND_ROUTING, LEGEND_TRACE, LIST_LABEL, LOADING_MAP, LOADING_TRACE, MAP_LABEL, MAP_MODES, MESSAGE_TRACE,
  NO_MATCHES, NOTHING_SELECTED, OFF_MAP, OPEN_ACTIVITY, OPEN_IN_ACTIVITY, OPEN_PARTICIPANTS, OPEN_TOPICS, OPEN_WORK, POST_TOPIC, RELAYOUT, ROUTING_NOW,
  SCOPE_MACHINE, SEARCH_MAP, SEARCH_PLACEHOLDER, SEND_BROADCAST, SEND_DIRECT, SHOW_EVERYTHING, SHOW_MORE, SHOW_SESSIONS, THREAD_LABEL, TRACE_HINT,
} from "./map-words"
import { MembershipEditor, NO_CONTROL, type Selection } from "./memberships"
import { useReadNames, useTrace, type MessagingProps } from "./model"

const loadRenderer = () => import("./map-render")

const ITEM = "flex max-w-full min-w-0 flex-1 items-baseline gap-1.5 truncate rounded px-2 py-1 text-left text-sm hover:bg-accent aria-pressed:bg-accent aria-pressed:font-medium focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:py-2.5"
const ITEM_SELECTOR = "[data-map-item]"
const EMPTY: ReadonlySet<string> = new Set()
const LAYERS = Object.keys(LAYER_NAMES) as Layer[]
const UNFOCUS = { topic: undefined, participant: undefined, group: undefined }

type Local = { scope: string; flipped: ReadonlySet<string>; caps: Caps; selected: string | null }
type Reveal = { id: string; tick: number }

const pillTone = (tone: Tone) => (tone === "default" ? "muted" : tone)
const editable = (selection: Selection) => selection.targets.some(target => target.live?.control || target.agent?.revision)

/** The hub's routing as a map: topics, wildcards, broadcasts and groups into sessions grouped by machine, or one
 * message's recorded receipts. A list beside it holds the same items and links for keyboards and narrow screens, and
 * every action opens the same editors and views the tables do. */
export function MapView({ data, search, go, compose, refresh }: MessagingProps) {
  const tracing = search.seq !== undefined
  const spaces = useApp(state => state.spaces)
  const read = useReadNames()
  const { trace, error } = useTrace(search.seq)
  const focus = useMemo(() => (tracing ? null : focusOf(data, search)), [data, search, tracing])
  const scope = tracing ? `trace:${search.seq}` : `routing:${focus?.id ?? ""}:${search.node ?? ""}`
  const initial = focus?.present ? focus.id : null
  const [local, setLocal] = useState<Local>({ scope, flipped: EMPTY, caps: {}, selected: initial })
  const current: Local = local.scope === scope ? local : { scope, flipped: EMPTY, caps: {}, selected: initial }
  const update = (patch: Partial<Local>) => setLocal({ ...current, ...patch })
  const [hidden, setHidden] = useState<ReadonlySet<Layer>>(() => new Set())
  const [query, setQuery] = useState("")
  const [fit, setFit] = useState(0)
  const [layout, setLayout] = useState(0)
  const [reveal, setReveal] = useState<Reveal | null>(null)
  const [failed, setFailed] = useState(false)
  const [editing, setEditing] = useState<Selection | null>(null)

  const graph = useMemo(() => {
    if (tracing) return trace ? readGraph(traceGraph(trace, current.caps), spaces) : null
    return readGraph(routingGraph(data, { scope: search.node, focus: focus?.present ? focus.id : undefined, flipped: current.flipped, caps: current.caps, hidden }), spaces)
  }, [tracing, trace, data, search.node, focus, current.flipped, current.caps, hidden, spaces])
  const needle = query.trim().toLowerCase()
  const matched = useMemo(() => new Set(needle && graph ? graph.nodes.filter(node => `${node.label} ${node.status}`.toLowerCase().includes(needle)).map(node => node.id) : []), [graph, needle])
  const nodes = useMemo(() => new Map(graph?.nodes.map(node => [node.id, node])), [graph])
  const selectedNode = current.selected ? nodes.get(current.selected) : undefined
  const selectedEdge = current.selected && !selectedNode ? graph?.edges.find(edge => edge.id === current.selected) : undefined

  const select = (id: string | null) => update({ selected: id })
  const toggleMachine = (id: string) => {
    const flipped = new Set(current.flipped)
    if (!flipped.delete(id)) flipped.add(id)
    update({ flipped })
  }
  const focusOn = (node: MapNode) => {
    if (node.kind === "topic") go({ ...UNFOCUS, topic: node.ref })
    if (node.kind === "member") go({ ...UNFOCUS, participant: node.ref })
    if (node.kind === "group") go({ ...UNFOCUS, group: node.ref })
  }
  const open = (id: string) => {
    const node = nodes.get(id)
    if (!node) return
    if (node.kind === "machine") toggleMachine(id)
    else if (node.kind === "more" && node.ref) update({ caps: raised(current.caps, node.ref), selected: null })
    else if (!tracing) focusOn(node)
  }
  const events: MapEvents = { select, open }
  const findFirst = () => {
    const first = graph?.nodes.find(node => matched.has(node.id))
    if (!first) return
    select(first.id)
    setReveal({ id: first.id, tick: (reveal?.tick ?? 0) + 1 })
  }
  const flip = (layer: Layer) => {
    const next = new Set(hidden)
    if (!next.delete(layer)) next.add(layer)
    setHidden(next)
  }

  return <section aria-label={MAP_LABEL} className="@container flex min-h-0 flex-1 flex-col" data-testid="messaging-map">
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2">
      <div role="group" aria-label={MAP_MODES} className="flex rounded-lg border p-0.5">
        <Button size="sm" variant={tracing ? "ghost" : "secondary"} aria-pressed={!tracing} className="pointer-coarse:min-h-11" onClick={() => go({ seq: undefined })}>{ROUTING_NOW}</Button>
        <Button size="sm" variant={tracing ? "secondary" : "ghost"} aria-pressed={tracing} className="pointer-coarse:min-h-11" disabled={!tracing} title={tracing ? undefined : TRACE_HINT}>{MESSAGE_TRACE}</Button>
      </div>
      <div className="relative min-w-40 flex-1 @2xl:max-w-72">
        <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
        <Input type="search" aria-label={SEARCH_MAP} placeholder={SEARCH_PLACEHOLDER} className="h-8 pl-7 pointer-coarse:h-11" value={query}
          onChange={event => setQuery(event.target.value)} onKeyDown={event => { if (event.key === "Enter") findFirst() }} />
      </div>
      {!tracing && <div role="group" aria-label={LAYERS_LABEL} className="flex flex-wrap gap-1">
        {LAYERS.map(layer => <Button key={layer} size="sm" variant={hidden.has(layer) ? "ghost" : "outline"} aria-pressed={!hidden.has(layer)} className="pointer-coarse:min-h-11 aria-[pressed=false]:text-muted-foreground aria-[pressed=false]:line-through" onClick={() => flip(layer)}>{LAYER_NAMES[layer]}</Button>)}
      </div>}
      <div className="ml-auto flex gap-1">
        <Button size="icon-sm" variant="outline" className="pointer-coarse:size-11" aria-label={RELAYOUT} title={RELAYOUT} disabled={failed} onClick={() => setLayout(value => value + 1)}><RefreshCwIcon /></Button>
        <Button size="icon-sm" variant="outline" className="pointer-coarse:size-11" aria-label={FIT} title={FIT} disabled={failed} onClick={() => setFit(value => value + 1)}><Maximize2Icon /></Button>
      </div>
    </div>
    <div className="space-y-2 px-3 py-2">
      <div role="note" aria-label={LEGEND_LABEL} className="flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted-foreground">
        {(tracing ? LEGEND_TRACE : LEGEND_ROUTING).map(line => <span key={line}>{line}</span>)}
        {!tracing && <span>{TRACE_HINT} <button type="button" className="underline underline-offset-2 pointer-coarse:py-2" onClick={() => go({ view: "activity" })}>{OPEN_ACTIVITY}</button></span>}
      </div>
      {focus && !focus.present && <Notice tone="warning" action={<Button size="xs" variant="outline" onClick={() => go(UNFOCUS)}>{SHOW_EVERYTHING}</Button>}>{gone(read(focus.name))}</Notice>}
      {focus?.present && <div className="flex flex-wrap items-center gap-2 text-sm">
        <CrosshairIcon aria-hidden className="size-3.5 text-muted-foreground" />
        <span>{read(focus.name)}</span>
        <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => go(UNFOCUS)}>{SHOW_EVERYTHING}</Button>
      </div>}
      {tracing && error && <Notice tone="danger">{error}</Notice>}
      {failed && <Notice tone="info">{CANVAS_FAILED}</Notice>}
    </div>
    {tracing && !trace && !error && <p role="status" className="px-3 py-6 text-sm text-muted-foreground">{LOADING_TRACE}</p>}
    {graph && graph.nodes.length === 0 && <EmptyState icon={NetworkIcon} className="m-3">{EMPTY_ROUTING}</EmptyState>}
    {graph && graph.nodes.length > 0 && <div className="flex min-h-0 flex-1 flex-col overflow-y-auto @4xl:flex-row @4xl:overflow-hidden">
      <nav aria-label={LIST_LABEL} className="order-3 shrink-0 border-t p-2 @4xl:order-1 @4xl:w-72 @4xl:overflow-y-auto @4xl:border-t-0 @4xl:border-r">
        <MapList graph={graph} needle={needle} matched={matched} selected={current.selected} select={select} open={open} />
      </nav>
      {!failed && <div className="relative order-1 flex h-80 min-w-0 shrink-0 flex-col @4xl:order-2 @4xl:h-auto @4xl:flex-1">
        <MapCanvas graph={graph} scope={`${scope}:${layout}`} selected={current.selected} matched={matched} fit={fit} reveal={reveal} events={events} failed={() => setFailed(true)} />
      </div>}
      <aside aria-label={DETAILS_LABEL} className={cn("order-2 shrink-0 border-t p-3 text-sm @4xl:order-3 @4xl:w-80 @4xl:overflow-y-auto @4xl:border-t-0 @4xl:border-l", failed && "@4xl:flex-1")}>
        {selectedNode && <NodeDetails node={selectedNode} tracing={tracing} go={go} compose={compose} focusOn={focusOn} open={open} edit={setEditing} close={() => select(null)} />}
        {selectedEdge && <EdgeDetails edge={selectedEdge} nodes={nodes} edit={setEditing} close={() => select(null)} />}
        {current.selected && !selectedNode && !selectedEdge && <Notice tone="info" action={<Button size="xs" variant="outline" onClick={() => select(null)}>{CLOSE_DETAILS}</Button>}>{OFF_MAP}</Notice>}
        {!current.selected && (tracing && trace ? <TraceSummary trace={trace} go={go} /> : <p className="text-muted-foreground">{NOTHING_SELECTED}</p>)}
      </aside>
    </div>}
    {editing && <MembershipEditor data={data} refresh={refresh} selection={editing} close={() => setEditing(null)} />}
  </section>
}

type CanvasProps = { graph: MapGraph; scope: string; selected: string | null; matched: ReadonlySet<string>; fit: number; reveal: Reveal | null; events: MapEvents; failed: () => void }

/** The map drawn with Cytoscape, loaded only once a map shows. Updates keep every drawn node where it is and the view
 * where the reader left it; a new scope lays the map out afresh. */
function MapCanvas({ graph, scope, selected, matched, fit, reveal, events, failed }: CanvasProps) {
  const container = useRef<HTMLDivElement>(null)
  const renderer = useRef<MapRenderer | null>(null)
  const latest = useRef({ events, failed })
  latest.current = { events, failed }
  const drawn = useRef({ structure: "", scope: "" })
  const [mounted, setMounted] = useState(0)
  const animate = !useReducedMotion()
  useEffect(() => {
    let live = true
    loadRenderer().then(({ mount }) => {
      if (!live || !container.current) return
      renderer.current = mount(container.current, { select: id => latest.current.events.select(id), open: id => latest.current.events.open(id) })
      drawn.current = { structure: "", scope: "" }
      setMounted(count => count + 1)
    }).catch(() => { if (live) latest.current.failed() })
    return () => {
      live = false
      renderer.current?.destroy()
      renderer.current = null
    }
  }, [])
  useEffect(() => {
    const canvas = renderer.current
    if (!canvas) return
    const structure = JSON.stringify([graph.nodes.map(node => [node.id, node.label, node.status, node.parent, node.tone]), graph.edges.map(edge => [edge.id, edge.label, edge.tone, edge.dashed])])
    if (structure !== drawn.current.structure || scope !== drawn.current.scope) {
      canvas.draw(graph.nodes, graph.edges, scope !== drawn.current.scope)
      drawn.current = { structure, scope }
    }
    canvas.mark(selected, matched)
  }, [mounted, graph, scope, selected, matched])
  useEffect(() => { if (fit > 0) renderer.current?.fit() }, [fit])
  useEffect(() => { if (reveal) renderer.current?.reveal(reveal.id, animate) }, [reveal])
  return <>
    {mounted === 0 && <p role="status" className="absolute inset-0 flex items-center justify-center text-sm text-muted-foreground">{LOADING_MAP}</p>}
    <div ref={container} role="img" aria-label={canvasLabel(graph.nodes.length, graph.edges.length)} className="size-full min-h-64" data-testid="messaging-map-canvas" />
  </>
}

type ListProps = {
  graph: MapGraph
  needle: string
  matched: ReadonlySet<string>
  selected: string | null
  select: (id: string) => void
  open: (id: string) => void
}

/** Moves the keyboard between the list's items with the arrow keys, Home and End. */
function moveFocus(event: KeyboardEvent<HTMLElement>) {
  const items = [...event.currentTarget.querySelectorAll<HTMLElement>(ITEM_SELECTOR)]
  const index = items.indexOf(document.activeElement as HTMLElement)
  const next = { ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: items.length - 1 }[event.key]
  if (next === undefined || items.length === 0) return
  event.preventDefault()
  items[Math.max(0, Math.min(items.length - 1, next))].focus()
}

/** The map as a tree: machines hold their sessions, and every item lists the links that leave it. */
function MapList({ graph, needle, matched, selected, select, open }: ListProps) {
  const children = new Map<string, MapNode[]>()
  for (const node of graph.nodes) if (node.parent) children.set(node.parent, [...children.get(node.parent) ?? [], node])
  const outgoing = new Map<string, MapEdge[]>()
  for (const edge of graph.edges) outgoing.set(edge.source, [...outgoing.get(edge.source) ?? [], edge])
  const labels = new Map(graph.nodes.map(node => [node.id, node.label]))
  const roots = needle ? graph.nodes.filter(node => matched.has(node.id)) : graph.nodes.filter(node => !node.parent)
  const item = (node: MapNode): ReactNode => {
    const inside = needle ? [] : children.get(node.id) ?? []
    return <li key={node.id}>
      <div className="flex items-center gap-0.5">
        {node.collapsed !== undefined ? <Button size="icon-xs" variant="ghost" className="pointer-coarse:size-11" aria-expanded={!node.collapsed} aria-label={`${node.collapsed ? SHOW_SESSIONS : HIDE_SESSIONS}: ${node.label}`} onClick={() => open(node.id)}>
          {node.collapsed ? <ChevronRightIcon /> : <ChevronDownIcon />}
        </Button> : <span aria-hidden className="w-6 shrink-0" />}
        <button type="button" data-map-item className={cn(ITEM, "flex-wrap gap-y-0")} aria-pressed={selected === node.id} onClick={() => select(node.id)} onDoubleClick={() => open(node.id)}>
          <span className="truncate">{node.label}</span>
          <span className="shrink-0 text-xs font-normal text-muted-foreground">{KIND_NAMES[node.kind]}{node.status ? ` · ${node.status}` : ""}</span>
        </button>
        {node.kind === "more" && <Button size="xs" variant="outline" className="pointer-coarse:min-h-11" onClick={() => open(node.id)}>{SHOW_MORE}</Button>}
      </div>
      {(outgoing.get(node.id)?.length ?? 0) > 0 && <ul className="ml-8 border-l pl-1">
        {outgoing.get(node.id)!.map(edge => <li key={edge.id}>
          <button type="button" data-map-item className={cn(ITEM, "text-xs text-muted-foreground")} aria-pressed={selected === edge.id} onClick={() => select(edge.id)}>
            <span className="truncate">→ {labels.get(edge.target) ?? edge.target}</span>
            {edge.label && <span className="shrink-0">· {edge.label}</span>}
          </button>
        </li>)}
      </ul>}
      {inside.length > 0 && <ul className="ml-4">{inside.map(item)}</ul>}
    </li>
  }
  if (roots.length === 0) return <p className="px-2 py-1 text-sm text-muted-foreground">{NO_MATCHES}</p>
  return <ul onKeyDown={moveFocus} className="space-y-0.5">{roots.map(item)}</ul>
}

type DetailsProps = Pick<MessagingProps, "go" | "compose"> & {
  node: MapNode
  tracing: boolean
  focusOn: (node: MapNode) => void
  open: (id: string) => void
  edit: (selection: Selection) => void
  close: () => void
}

function Heading({ kind, label, status, tone, close }: { kind: string; label: string; status?: string; tone: Tone; close: () => void }) {
  return <div className="mb-2 flex items-start gap-2">
    <div className="min-w-0 flex-1">
      <p className="text-xs text-muted-foreground">{kind}</p>
      <h3 className="font-medium wrap-anywhere">{label}</h3>
    </div>
    {status && <StatusPill size="sm" tone={pillTone(tone)} label={status} />}
    <Button size="icon-xs" variant="ghost" className="pointer-coarse:size-11" aria-label={CLOSE_DETAILS} title={CLOSE_DETAILS} onClick={close}><XIcon /></Button>
  </div>
}

function Lines({ lines }: { lines: string[] }) {
  return <div className="space-y-1 text-muted-foreground">{lines.map(line => <p key={line}>{line}</p>)}</div>
}

/** What one item is and why it is on the map, with what the reader can do about it. */
function NodeDetails({ node, tracing, go, compose, focusOn, open, edit, close }: DetailsProps) {
  const membership = node.recipient ? { targets: [node.recipient] } : null
  const action = (label: string, run: () => void, icon?: ReactNode, disabled = false) =>
    <Button key={label} size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={disabled} onClick={run}>{icon}{label}</Button>
  const actions = [
    !tracing && ["topic", "member", "group"].includes(node.kind) && action(FOCUS_HERE, () => focusOn(node), <CrosshairIcon />),
    node.kind === "topic" && action(OPEN_TOPICS, () => go({ view: "topics", topic: node.ref })),
    node.kind === "topic" && !tracing && action(POST_TOPIC, () => compose("topic", node.ref), <SendIcon />, node.status === "archived"),
    node.kind === "member" && action(OPEN_PARTICIPANTS, () => go({ view: "participants", participant: node.ref })),
    node.kind === "member" && action(SEND_DIRECT, () => compose("direct", node.ref), <SendIcon />),
    membership && editable(membership) && action(CHANGE_MEMBERSHIP, () => edit(membership)),
    (node.kind === "group" || node.kind === "work") && action(OPEN_WORK, () => go({ view: "work", group: node.ref })),
    node.kind === "broadcast" && !tracing && action(SEND_BROADCAST, () => compose("broadcast"), <SendIcon />),
    node.collapsed !== undefined && action(node.collapsed ? SHOW_SESSIONS : HIDE_SESSIONS, () => open(node.id)),
    node.kind === "machine" && !tracing && action(SCOPE_MACHINE, () => go({ node: node.ref })),
    node.kind === "more" && action(SHOW_MORE, () => open(node.id)),
  ].filter(Boolean)
  return <div>
    <Heading kind={KIND_NAMES[node.kind]} label={node.label} status={node.status} tone={node.tone} close={close} />
    <Lines lines={node.details} />
    {membership && !editable(membership) && <p className="mt-2 text-xs text-muted-foreground">{NO_CONTROL}</p>}
    {actions.length > 0 && <div className="mt-3 flex flex-wrap gap-2">{actions}</div>}
  </div>
}

/** Why mail can travel one link, and the membership change that would remove it. */
function EdgeDetails({ edge, nodes, edit, close }: { edge: MapEdge; nodes: ReadonlyMap<string, MapNode>; edit: (selection: Selection) => void; close: () => void }) {
  const name = (id: string) => nodes.get(id)?.label ?? id
  return <div>
    <Heading kind={LINK} label={`${name(edge.source)} → ${name(edge.target)}`} status={edge.label} tone={edge.tone} close={close} />
    <Lines lines={edge.details} />
    {edge.change && (editable(edge.change)
      ? <Button size="sm" variant="outline" className="mt-3 pointer-coarse:min-h-11" onClick={() => edit(edge.change!)}>{CHANGE_MEMBERSHIP}</Button>
      : <p className="mt-2 text-xs text-muted-foreground">{NO_CONTROL}</p>)}
  </div>
}

/** The traced message itself, its thread, and a way back to its full record. */
function TraceSummary({ trace, go }: { trace: Trace; go: MessagingProps["go"] }) {
  const read = useReadNames()
  const { message } = trace
  return <div className="space-y-2">
    <p className="text-xs text-muted-foreground">{message.kind}{message.topic ? ` · ${read(message.topic)}` : ""}</p>
    <h3 className="font-medium">{senderName(message)}</h3>
    <p className="text-muted-foreground">{new Date(message.created_ms).toLocaleString()}</p>
    <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => go({ view: "activity", seq: message.seq })}>{OPEN_IN_ACTIVITY}</Button>
    {trace.thread.length > 1 && <div>
      <p className="mt-3 text-xs font-medium text-muted-foreground">{THREAD_LABEL}</p>
      <ul>{trace.thread.map(entry => <li key={entry.seq}>
        <button type="button" className={ITEM} aria-current={entry.seq === message.seq} disabled={entry.seq === message.seq} onClick={() => go({ seq: entry.seq })}>
          <span className="truncate">{senderName(entry)}</span>
          <span className="shrink-0 text-xs text-muted-foreground">{new Date(entry.created_ms).toLocaleString()}</span>
        </button>
      </li>)}</ul>
    </div>}
  </div>
}
