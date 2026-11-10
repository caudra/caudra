import { useEffect, useId, useMemo, useRef, useState } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { useDefaultLayout, usePanelRef } from "react-resizable-panels"
import { cn } from "cn"
import {
  ArrowDownIcon, ArrowUpIcon, CaseSensitiveIcon, ChevronDownIcon, ChevronUpIcon, CloudDownloadIcon, ListFilterIcon, LoaderCircleIcon,
  LocateFixedIcon, PanelRightIcon, RefreshCwIcon,
} from "lucide-react"

import type { TabId, WorktreeTab } from "@/center/model"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable"
import { useSmallScreen } from "@/hooks/use-mobile"
import { useApp } from "@/store"
import { WorkbenchDialog, type ActionDialog } from "../../dialogs"
import type { HostedWorkbench } from "../../editors"
import { HostedTab } from "../../hosted-tab"
import { useOpenInTab } from "../../open"
import type { GraphQuery } from "../../schema"
import { worktreeRefOf } from "../../use-worktree"
import { useCommitDetail } from "../commit-detail"
import { syncState } from "../model"
import { Action, GitOutputPanel } from "../parts"
import { gitMoved, remoteActions, useGitRunner, useRefs } from "../use-git"
import { useInWorktree } from "../working-tree"
import { changesetOf, commitActions, fileCommands } from "../graph/actions"
import { ROW_HEIGHT } from "../graph/lanes"
import { ShallowNotice } from "../graph/row"
import { AUTO_SOURCE, SourceMenu, sourceLabel } from "../graph/source-menu"
import { itemGraph, OVERSCAN, useGraph, type GraphItem } from "../graph/use-graph"
import { readColumns, writeColumns, type ColumnSettings } from "./columns"
import { DetailPane, useChangesetFiles } from "./detail"
import { matchPosition, searchMatches, stepMatch, type Search } from "./search"
import { CommitTable } from "./table"

/** How many pages a search or a jump to a commit reads looking for it before it gives up. */
const MAX_SEEK_PAGES = 20
const ALL_SOURCE: GraphQuery = { source: "all" }
/** The storage id of the split between the commits and the details, which every graph tab shares. */
export const GRAPH_SPLIT = "caudra-graph-tab-split"

type GraphTabProps = { id: TabId; tab: WorktreeTab }

/** The worktree's commit graph in a tab: a table of commits beside the selected one's details. */
export default function GraphTab({ id, tab }: GraphTabProps) {
  return <HostedTab id={id} tab={tab}>{hosted => <GraphView id={id} hosted={hosted} />}</HostedTab>
}

const itemKey = ({ commit, row }: GraphItem) => commit?.id ?? row.kind

/** Reads further pages while `seeking` names something the loaded rows lack,
 * up to `MAX_SEEK_PAGES` for each thing sought. */
function useSeek(seeking: string | null, graph: ReturnType<typeof useGraph>) {
  const [seek, setSeek] = useState({ key: "", pages: 0 })
  const pages = seek.key === seeking ? seek.pages : 0
  const { loading, next, more } = graph
  useEffect(() => {
    if (seeking === null || loading || next === null || pages >= MAX_SEEK_PAGES) return
    setSeek({ key: seeking, pages: pages + 1 })
    more()
  }, [seeking, loading, next, more, pages])
  return seeking !== null && (next === null || pages >= MAX_SEEK_PAGES) && !loading
}

function GraphView({ id, hosted }: { id: TabId; hosted: HostedWorkbench }) {
  const { client, workbench, worktree } = hosted
  const openInTab = useOpenInTab()
  const worktreeRef = worktreeRefOf(worktree)
  const smallScreen = useSmallScreen()
  const git = useGitRunner(hosted)
  const refs = useRefs(client, workbench.batch, git.generation)
  const [query, setQuery] = useState<GraphQuery>(AUTO_SOURCE)
  const [moved, setMoved] = useState(workbench.batch.sequence)
  if (moved !== workbench.batch.sequence && gitMoved(workbench.batch)) setMoved(workbench.batch.sequence)
  const graph = useGraph(client, query, `${moved}:${git.generation}`)
  const graphs = useMemo(() => graph.items.map(itemGraph), [graph.items])
  const graphWidth = useMemo(() => graphs.reduce((widest, row) => Math.max(widest, row.width), 0), [graphs])
  const keys = useMemo(() => graph.items.map(itemKey), [graph.items])
  const [columns, setColumnsState] = useState(() => readColumns(localStorage))
  const setColumns = (next: ColumnSettings) => { writeColumns(localStorage, next); setColumnsState(next) }
  const [selectedKey, setSelectedKey] = useState<string | null>(null)
  const found = selectedKey === null ? -1 : keys.indexOf(selectedKey)
  const selected = found < 0 ? null : found
  const item = selected === null ? null : graph.items[selected]!
  const changeset = useMemo(() => item && changesetOf(item, { head: graph.head, upstream: graph.upstream }), [item, graph.head, graph.upstream])
  const detail = useChangesetFiles(client, changeset)
  const selectedCommit = useCommitDetail(client, item?.commit?.id ?? null)
  const present = useInWorktree(workbench, detail?.kind === "ready" ? detail.detail.files.map(file => file.path) : [])
  const commands = changeset && fileCommands(openInTab, worktreeRef, changeset, present)
  const [search, setSearch] = useState<Search>({ query: "", caseSensitive: false })
  const [jump, setJump] = useState(false)
  const matches = useMemo(() => searchMatches(graph.items, search), [graph.items, search])
  const matchSet = useMemo(() => new Set(matches), [matches])
  const [pending, setPending] = useState<string | null>(null)
  const reveal = useApp(state => state.revealCommit[id])
  const [revealed, setRevealed] = useState(0)
  if (reveal && reveal.nonce !== revealed) { setRevealed(reveal.nonce); setPending(reveal.commit) }
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const scroll = useRef<HTMLDivElement>(null)
  const searchBox = useRef<HTMLInputElement>(null)
  const details = usePanelRef()
  const orientation = smallScreen ? "vertical" : "horizontal"
  const split = useDefaultLayout({ id: `${GRAPH_SPLIT}-${orientation}` })
  const rowPrefix = useId()
  const actions = remoteActions(client, git.run, syncState(refs))
  const busy = !!git.running

  const virtualizer = useVirtualizer({ count: graph.items.length, getScrollElement: () => scroll.current, estimateSize: () => ROW_HEIGHT, overscan: OVERSCAN, getItemKey: index => keys[index]! })
  const shown = virtualizer.getVirtualItems()
  const last = shown.at(-1)?.index ?? -1
  const { more } = graph
  useEffect(() => { if (last >= 0 && last >= graph.items.length - shown.length * 2) more() }, [last, graph.items.length, shown.length, more])

  const select = (index: number | null, align: "auto" | "center" = "auto") => {
    setSelectedKey(index === null ? null : keys[index]!)
    if (index !== null) virtualizer.scrollToIndex(index, { align })
  }
  const exhausted = useSeek(pending !== null ? `reveal:${pending}` : search.query && matches.length === 0 ? `search:${search.caseSensitive}:${search.query}` : null, graph)
  useEffect(() => {
    if (pending === null) return
    const index = keys.indexOf(pending)
    if (index >= 0) { select(index, "center"); setPending(null) }
    else if (exhausted) { if (query.source === "all") setPending(null); else setQuery(ALL_SOURCE) }
  })
  useEffect(() => {
    if (!jump || matches.length === 0) return
    setJump(false)
    select(matches[0]!, "center")
  })

  const step = (direction: 1 | -1) => {
    const target = stepMatch(matches, selected, direction)
    if (target !== null) select(target, "center")
  }
  const toggleDetails = () => { if (details.current?.isCollapsed()) details.current.expand(); else details.current?.collapse() }
  const view = (commit: string) => openInTab.commit(worktreeRef, commit)
  const activate = (index: number) => {
    select(index)
    const commit = graph.items[index]?.commit
    if (commit) { view(commit.id); return }
    const first = index === selected && detail?.kind === "ready" ? detail.detail.files[0] : undefined
    if (commands && first) commands.openChanges(first, true)
    else if (details.current?.isCollapsed()) details.current.expand()
  }
  const markerLabel = (marker: GraphItem) => marker.row.kind === "incoming" ? `Incoming Changes${graph.upstream ? ` (${graph.upstream.name})` : ""}` : "Outgoing Changes"
  const position = matchPosition(matches, selected)
  const noMatch = !!search.query && matches.length === 0 && !graph.loading
  const status = graph.error ?? (graph.loading && graph.items.length === 0 ? "Loading history…" : !graph.loading && graph.items.length === 0 ? "No commits yet." : null)

  return <div className="flex min-h-0 min-w-0 flex-1 flex-col" onKeyDown={event => {
    if ((event.metaKey || event.ctrlKey) && event.key === "f") { event.preventDefault(); searchBox.current?.select() }
  }}>
    <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-1 border-b px-2 py-1">
      <SourceMenu query={query} setQuery={setQuery} refs={refs}>
        <Button variant="ghost" size="xs" className="max-w-48 rounded-sm" aria-label={`Graph source: ${sourceLabel(query)}`}><ListFilterIcon /><span className="truncate">{sourceLabel(query)}</span></Button>
      </SourceMenu>
      <div className="relative flex min-w-40 flex-1 items-center sm:max-w-96">
        <Input ref={searchBox} aria-label="Search commits" placeholder="Search message, author or hash" value={search.query} aria-invalid={noMatch || undefined}
          className={cn("h-7 rounded-sm pr-8 text-[13px] md:text-[13px]", noMatch && "bg-destructive/10")}
          onChange={event => { setSearch({ ...search, query: event.target.value }); setJump(!!event.target.value) }}
          onKeyDown={event => {
            if (event.key === "Enter") { event.preventDefault(); step(event.shiftKey ? -1 : 1) }
            else if (event.key === "Escape" && search.query) { event.preventDefault(); setSearch({ ...search, query: "" }) }
          }} />
        <Button variant="ghost" size="icon-xs" aria-label="Match Case" aria-pressed={search.caseSensitive} title="Match Case"
          className={cn("absolute right-0.5 rounded-sm", search.caseSensitive && "bg-accent text-foreground")} onClick={() => { setSearch({ ...search, caseSensitive: !search.caseSensitive }); setJump(true) }}><CaseSensitiveIcon /></Button>
      </div>
      {search.query && <>
        <span role="status" className={cn("min-w-14 text-xs tabular-nums", matches.length === 0 && "text-muted-foreground")}>
          {graph.loading ? <LoaderCircleIcon aria-label="Searching" className="inline size-3.5 animate-spin motion-reduce:animate-none" /> : matches.length === 0 ? "No results" : `${position} of ${matches.length}`}
        </span>
        <Action label="Previous Match (Shift+Enter)" disabled={matches.length === 0} onClick={() => step(-1)}><ChevronUpIcon /></Action>
        <Action label="Next Match (Enter)" disabled={matches.length === 0} onClick={() => step(1)}><ChevronDownIcon /></Action>
      </>}
      <span className="flex-1" />
      {git.running && <span role="status" className="truncate text-xs text-muted-foreground">{git.running}…</span>}
      <Action label="Go to Current History Item" disabled={!graph.head} onClick={() => { if (graph.head) setPending(graph.head) }}><LocateFixedIcon /></Action>
      <Action label="Fetch" disabled={busy} onClick={() => { void actions.fetch() }}><CloudDownloadIcon /></Action>
      <Action label="Pull" disabled={busy} onClick={() => { void actions.pull() }}><ArrowDownIcon /></Action>
      <Action label="Push" disabled={busy} onClick={() => { void actions.push() }}><ArrowUpIcon /></Action>
      <Action label="Refresh" disabled={busy} onClick={() => { void git.run("Refresh", async () => undefined) }}><RefreshCwIcon className={cn(graph.loading && "animate-spin motion-reduce:animate-none")} /></Action>
      <Action label="Toggle Details" onClick={toggleDetails}><PanelRightIcon /></Action>
    </div>
    <GitOutputPanel git={git} />
    <ResizablePanelGroup orientation={orientation} className="min-h-0 flex-1" defaultLayout={split.defaultLayout} onLayoutChanged={split.onLayoutChanged}>
      <ResizablePanel id="commits" minSize="160px" className="flex min-h-0 min-w-0 flex-col">
        <CommitTable label="Commits" items={graph.items} graphs={graphs} graphWidth={graphWidth} columns={columns} setColumns={setColumns}
          selected={selected} select={index => select(index)} activate={activate} search={search} matches={matchSet}
          markerLabel={markerLabel} actions={commit => commitActions(commit, client, git, setDialog, { view: () => view(commit.id) })} scroll={scroll} virtualizer={virtualizer}
          rowId={index => `${rowPrefix}-${index}`} status={status}
          footer={graph.shallow && graph.next === null && <ShallowNotice actions={actions} busy={busy} />} />
      </ResizablePanel>
      <ResizableHandle aria-label="Resize commit details" />
      <ResizablePanel id="details" panelRef={details} defaultSize="35%" minSize="200px" collapsible collapsedSize="0px" className="flex min-h-0 min-w-0 flex-col">
        <DetailPane item={item} detail={detail} upstream={graph.upstream?.name ?? null} close={() => select(null)}
          select={commit => setPending(commit)} commands={commands} view={view}
          webUrl={selectedCommit?.kind === "ready" ? selectedCommit.value.web_url : null} />
      </ResizablePanel>
    </ResizablePanelGroup>
    {dialog && <WorkbenchDialog key={dialog.title} action={dialog} close={() => setDialog(current => current === dialog ? null : current)} />}
  </div>
}
