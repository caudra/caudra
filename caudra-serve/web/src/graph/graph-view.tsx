import { useEffect, useMemo, useState } from "react"
import { useRouter } from "@tanstack/react-router"
import { FileCodeIcon, MessageSquarePlusIcon, XIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#web/components/ui/tabs"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { usePanel } from "#web/router"
import { useAddToChat } from "#web/workbench/open"
import { graphClient } from "@/graph/client"
import { EMPTY_GRAPH_STATE, GRAPH_PANES, linkOf, parseGraphLink, targetOf, viewOf, type GraphPane, type GraphState } from "@/graph/link"
import type { GraphNode } from "@/graph/schema"
import type { workbenchClient } from "@/workbench/client"
import { ChangesPane } from "./changes-pane"
import { EvidencePane } from "./evidence-pane"
import { FocusPane } from "./focus-pane"
import {
  ADD_TO_CHAT, CLEAR_SELECTION, counted, EVIDENCE, GRAPH_PANES_LABEL, GRAPHS_OFF_STEPS, GRAPHS_OFF_TITLE, LOADING_GRAPH, NO_SESSION, OPEN_AS_TEXT, OUTLINE_LABEL,
  PANE_NAMES, SEARCH_HINT, SEARCH_LABEL, SEARCH_PLACEHOLDER, SELECTION_LABEL, TRY_AGAIN,
} from "./graph-words"
import { OutlineTree, type TableQuery } from "./outline"
import { PathsPane } from "./paths-pane"
import { ReviewPane } from "./review-pane"
import { RevisionPicker } from "./revision-picker"
import { GraphSearch } from "./search"
import { SendDialog } from "./send-dialog"
import { RecordsTable, type RowItem } from "./table"
import { TimeBar } from "./time-bar"
import { shown, useRead } from "./use-read"

const MAX_SELECTED = 50
const REVISION_PAGE = 50

type GraphViewProps = {
  /** The tab the view shows in, whose state the page's address keeps. */
  tab: string
  path: string
  client: ReturnType<typeof workbenchClient>
  /** The working tree's version of the file, which changes when the file does. */
  version: string | undefined
  /** Whether the tab has the keyboard, so its state goes in the address. */
  focused: boolean
  openSource: () => void
}

/** The state the address keeps for tab `tab`, or none. */
function linkedState(search: unknown, tab: string): GraphState {
  const link = parseGraphLink((search as { graph?: unknown } | undefined)?.graph)
  if (link?.tab !== tab) return EMPTY_GRAPH_STATE
  const { tab: _, ...state } = link
  return state
}

/** A `.cgraph` file read through the graph engine: search, the schema, a table of its records,
 * the links around a focus, paths, changes between revisions, the records waiting for review, and
 * the evidence for one record, each at one view of valid and known time. The browser never reads the file itself. */
export default function GraphView({ tab, path, client, version, focused, openSource }: GraphViewProps) {
  const router = useRouter({ warn: false })
  const graph = useMemo(() => graphClient(client), [client])
  const [state, setState] = useState<GraphState>(() => linkedState(router?.latestLocation.search, tab))
  const [query, setQuery] = useState<TableQuery>({})
  const [sending, setSending] = useState(false)
  const [nonce, setNonce] = useState(0)
  const phone = usePhoneLayout()
  const { sessionId } = usePanel()
  const addToChat = useAddToChat()
  useEffect(() => {
    if (focused && router) void router.navigate({ to: ".", search: previous => ({ ...previous, graph: linkOf(tab, state) }), replace: true })
  }, [focused, state])
  const update = (patch: Partial<GraphState>) => setState(current => ({ ...current, ...patch }))
  const target = targetOf(path, state)
  const view = viewOf(state)
  const file = JSON.stringify([path, state.revision ?? version, nonce])
  const scope = JSON.stringify([file, view])
  const outline = useRead(scope, signal => graph.outline(target, view, { signal }))
  const revisions = useRead(JSON.stringify([path, version]), signal => graph.revisions(path, { limit: REVISION_PAGE }, { signal }))
  const schema = shown(outline)
  const select = (id: string, add: boolean) => setState(current => {
    if (!add) return { ...current, selected: [id] }
    const selected = current.selected.includes(id) ? current.selected.filter(other => other !== id) : [...current.selected, id].slice(-MAX_SELECTED)
    return { ...current, selected }
  })
  const focusOn = (id: string) => update({ selected: [id], focus: id, expanded: [], pane: "focus" })
  const pickNode = (node: GraphNode, add: boolean) => (add ? select(node.id, true) : focusOn(node.id))
  const pickRow = (row: RowItem, add: boolean) => (add || row.record.kind !== "object" ? select(row.record.id, add) : focusOn(row.record.id))
  const search = (text: string, limit: number, signal: AbortSignal) => graph.search(target, { text, view, window: { limit } }, { signal })
  if (outline.kind === "failed" && outline.off) return <GraphsOff openSource={openSource} />
  const current = state.selected.at(-1)
  return <div className="@container flex min-h-0 flex-1 flex-col" data-testid="graph-view">
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-1.5">
      <GraphSearch search={search} scope={scope} outline={schema} label={SEARCH_LABEL} placeholder={SEARCH_PLACEHOLDER} hint={SEARCH_HINT} pick={pickNode} testId="graph-search" />
      {revisions.kind === "ready" && <RevisionPicker revisions={revisions.data} revision={state.revision} pick={revision => update({ revision })} />}
      <div role="group" aria-label={SELECTION_LABEL} className="flex items-center gap-1">
        {state.selected.length > 0 && <>
          <span role="status" className="text-xs text-muted-foreground">{counted(state.selected.length, "selected", "selected")}</span>
          <Button size="icon-xs" variant="ghost" className="pointer-coarse:size-11" aria-label={CLEAR_SELECTION} title={CLEAR_SELECTION} onClick={() => update({ selected: [] })}><XIcon /></Button>
        </>}
        <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={state.selected.length === 0 || !sessionId} title={sessionId ? undefined : NO_SESSION} onClick={() => setSending(true)}>
          <MessageSquarePlusIcon />{ADD_TO_CHAT}
        </Button>
      </div>
    </div>
    <TimeBar graph={graph} target={target} scope={file} state={state} update={update} />
    {outline.kind === "failed" && <div role="alert" className="wb-error">{outline.error} <Button size="xs" variant="outline" onClick={() => setNonce(value => value + 1)}>{TRY_AGAIN}</Button></div>}
    {outline.kind === "loading" && !schema && <p role="status" className="wb-empty">{LOADING_GRAPH}</p>}
    {schema && <div className="flex min-h-0 flex-1 flex-col overflow-y-auto @3xl:flex-row @3xl:overflow-hidden">
      <details open={!phone} className="shrink-0 border-b @3xl:w-56 @3xl:overflow-y-auto @3xl:border-r @3xl:border-b-0">
        <summary className="cursor-pointer px-3 py-1.5 text-xs font-medium text-muted-foreground pointer-coarse:py-3">{OUTLINE_LABEL}</summary>
        <OutlineTree outline={schema} query={query} show={next => { setQuery(next); update({ pane: "table" }) }} />
      </details>
      <Tabs value={state.pane} onValueChange={pane => update({ pane: pane as GraphPane })} className="flex min-h-[70dvh] min-w-0 flex-1 flex-col gap-0 @3xl:min-h-0">
        <TabsList aria-label={GRAPH_PANES_LABEL} className="m-1.5 shrink-0">
          {GRAPH_PANES.map(pane => <TabsTrigger key={pane} value={pane} className="px-3 pointer-coarse:min-h-10">{PANE_NAMES[pane]}</TabsTrigger>)}
        </TabsList>
        <TabsContent value="table" className="flex min-h-0 flex-col">
          <RecordsTable graph={graph} target={target} view={view} scope={scope} outline={schema} query={query} setQuery={setQuery} selected={state.selected} pick={pickRow} />
        </TabsContent>
        <TabsContent value="focus" className="flex min-h-0 flex-col">
          <FocusPane graph={graph} target={target} view={view} scope={scope} outline={schema} focus={state.focus} expanded={state.expanded} selected={state.selected}
            select={select} expand={id => update({ expanded: [...state.expanded.filter(other => other !== id), id] })} collapse={id => update({ expanded: state.expanded.filter(other => other !== id) })} />
        </TabsContent>
        <TabsContent value="paths" className="flex min-h-0 flex-col">
          <PathsPane graph={graph} target={target} view={view} scope={scope} outline={schema} state={state} update={update} search={search} choose={ids => update({ selected: ids.slice(0, MAX_SELECTED) })} />
        </TabsContent>
        <TabsContent value="changes" className="flex min-h-0 flex-col">
          <ChangesPane graph={graph} path={path} scope={file} outline={schema} revisions={revisions.kind === "ready" ? revisions.data : null} newer={state.revision} older={state.base} setOlder={base => update({ base })} />
        </TabsContent>
        <TabsContent value="review" className="flex min-h-0 flex-col">
          <ReviewPane graph={graph} path={path} scope={file} revisions={revisions.kind === "ready" ? revisions.data : null} revision={state.revision}
            reviewed={() => setNonce(value => value + 1)} show={id => select(id, false)} />
        </TabsContent>
      </Tabs>
      <aside aria-label={EVIDENCE} className="shrink-0 border-t @3xl:w-80 @3xl:overflow-y-auto @3xl:border-t-0 @3xl:border-l">
        <EvidencePane graph={graph} target={target} view={view} scope={scope} outline={schema} id={current} show={id => select(id, false)} />
      </aside>
    </div>}
    <SendDialog graph={graph} target={target} view={view} scope={scope} ids={state.selected} open={sending} close={() => setSending(false)} add={attachment => addToChat(attachment)} />
  </div>
}

/** Says graph documents are off on the server and how to turn them on, with the file's text a
 * click away. */
function GraphsOff({ openSource }: { openSource: () => void }) {
  return <div role="status" className="wb-empty space-y-2" data-testid="graphs-off">
    <p className="font-medium text-foreground">{GRAPHS_OFF_TITLE}</p>
    <p>{GRAPHS_OFF_STEPS}</p>
    <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={openSource}><FileCodeIcon />{OPEN_AS_TEXT}</Button>
  </div>
}
