import { useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react"
import { useDefaultLayout, usePanelRef } from "react-resizable-panels"
import { cn } from "cn"
import {
  CaseSensitiveIcon, ChevronDownIcon, ChevronUpIcon, GitBranchIcon, ListFilterIcon, LoaderCircleIcon, PanelBottomIcon, PanelRightIcon,
} from "lucide-react"

import { CommitCards } from "#web/board/named-cards"
import type { TabId, WorktreeTab } from "@/center/model"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "#web/components/ui/resizable"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { useStableHandlers } from "#web/hooks/use-stable-handlers"
import { StoreContext, useApp } from "@/store"
import { SHORT_HASH } from "@/workbench/model"
import { WorkbenchDialog, type ActionDialog } from "../../dialogs"
import type { HostedWorkbench } from "../../editors"
import { HostedTab } from "../../hosted-tab"
import { useOpenInTab, type OpenIntent } from "../../open"
import type { GraphSource } from "@/workbench/schema"
import { worktreeRefOf } from "../../use-worktree"
import { useCommitDetail } from "../commit-detail"
import { syncState } from "../model"
import { Action, GitOutputPanel } from "../parts"
import { FetchedNote, SyncMenu } from "../toolbar"
import { remoteActions, useGitRunner, useRefs } from "../use-git"
import { useInWorktree } from "../working-tree"
import { changesetOf, commitActions, fileCommands, rangeComparison } from "../graph/actions"
import { refStates } from "../graph/format"
import { ShallowNotice } from "../graph/row"
import { useGraphRequests } from "../graph/requests"
import { useBranchSessions, WorktreeActivity } from "../graph/session-marks"
import { commitSessions } from "../graph/sessions"
import { ALL_SOURCE, useGraphSource } from "../graph/graph-source"
import { SourceMenu, sourceLabel } from "../graph/source-menu"
import { itemGraph, itemKey, keepLatest, mapIn, useGraph, useSeek, type GraphItem } from "../graph/use-graph"
import { readColumns, writeColumns, type ColumnSettings } from "./columns"
import { DetailPane, useChangesetFiles } from "./detail"
import { matchPosition, searchMatches, stepMatch, type Search } from "./search"
import { CommitTable, type RowAnchor, type RowScroller } from "./table"

/** The storage id of the split between the commits and the details, which every graph tab shares. */
export const GRAPH_SPLIT = "caudra-graph-tab-split"
export const GO_TO_HEAD = "Go to Current History Item"
const DETACHED = "Detached at"
export const STACK_BELOW_PX = 640
const KEPT_VIEWS = 8

type GraphTabProps = { id: TabId; tab: WorktreeTab }
type KeptView = { selected: string | null; search: Search; anchor: RowAnchor; revealed: number }

const NEW_VIEW: KeptView = { selected: null, search: { query: "", caseSensitive: false }, anchor: null, revealed: 0 }
const views = new WeakMap<object, Map<TabId, KeptView>>()

function remember(store: object, id: TabId, change: Partial<KeptView>) {
  const kept = mapIn(views, store)
  keepLatest(kept, id, { ...kept.get(id) ?? NEW_VIEW, ...change }, KEPT_VIEWS)
}

function useNarrow(element: RefObject<HTMLElement | null>): boolean | null {
  const [narrow, setNarrow] = useState<boolean | null>(null)
  useLayoutEffect(() => {
    const measured = element.current!
    const measure = (width: number) => { if (width > 0) setNarrow(width < STACK_BELOW_PX) }
    measure(measured.getBoundingClientRect().width)
    const observer = new ResizeObserver(([entry]) => measure(entry!.contentRect.width))
    observer.observe(measured)
    return () => observer.disconnect()
  }, [element])
  return narrow
}

/** The worktree's commit graph in a tab: a table of commits beside the selected one's details. */
export default function GraphTab({ id, tab }: GraphTabProps) {
  return <HostedTab id={id} tab={tab}>{hosted => <GraphView id={id} hosted={hosted} />}</HostedTab>
}

function GraphView({ id, hosted }: { id: TabId; hosted: HostedWorkbench }) {
  const { client, workbench, worktree } = hosted
  const openInTab = useOpenInTab(id)
  const worktreeRef = worktreeRefOf(worktree)
  const smallScreen = useSmallScreen()
  const root = useRef<HTMLDivElement>(null)
  const narrow = useNarrow(root)
  const store = useContext(StoreContext)!
  const [kept] = useState(() => views.get(store)?.get(id) ?? NEW_VIEW)
  const git = useGitRunner(hosted)
  const refs = useRefs(client, workbench.batch, git.generation)
  const requests = useGraphRequests(worktree, workbench.batch.moved)
  const sessions = useBranchSessions(worktree)
  const states = useMemo(() => refStates(refs, requests, sessions), [refs, requests, sessions])
  const [chosen, choose] = useGraphSource(worktreeRef, refs)
  const [seeking, setSeeking] = useState(false)
  const source = seeking ? ALL_SOURCE : chosen
  const setSource = (next: GraphSource) => { setSeeking(false); choose(next) }
  const graph = useGraph(client, source, `${workbench.batch.moved}:${git.generation}`, { scope: store, name: id })
  const graphs = useMemo(() => graph.items.map(itemGraph), [graph.items])
  const graphWidth = useMemo(() => graphs.reduce((widest, row) => Math.max(widest, row.width), 0), [graphs])
  const keys = useMemo(() => graph.items.map(itemKey), [graph.items])
  const [columns, setColumnsState] = useState(() => readColumns(localStorage))
  const setColumns = (next: ColumnSettings) => { writeColumns(localStorage, next); setColumnsState(next) }
  const [selectedKey, setSelectedKey] = useState(kept.selected)
  const found = selectedKey === null ? -1 : keys.indexOf(selectedKey)
  const selected = found < 0 ? null : found
  const item = selected === null ? null : graph.items[selected]!
  const changeset = useMemo(() => item && changesetOf(item, { head: graph.head, upstream: graph.upstream }), [item, graph.head, graph.upstream])
  const detail = useChangesetFiles(client, changeset)
  const selectedCommit = useCommitDetail(client, item?.commit?.id ?? null)
  const paths = useMemo(() => detail?.kind === "ready" ? detail.detail.files.map(file => file.path) : [], [detail])
  const present = useInWorktree(workbench, paths)
  const commands = changeset && fileCommands(openInTab, worktreeRef, changeset, present)
  const [search, setSearch] = useState(kept.search)
  const [jump, setJump] = useState(false)
  const matches = useMemo(() => searchMatches(graph.items, search), [graph.items, search])
  const matchSet = useMemo(() => new Set(matches), [matches])
  const [pending, setPending] = useState<string | null>(null)
  const reveal = useApp(state => state.revealCommit[id])
  const [revealed, setRevealed] = useState(kept.revealed)
  if (reveal && reveal.nonce !== revealed) { setRevealed(reveal.nonce); setPending(reveal.commit) }
  useEffect(() => remember(store, id, { selected: selectedKey, search, revealed }), [store, id, selectedKey, search, revealed])
  const readAnchor = useCallback(() => views.get(store)?.get(id)?.anchor ?? null, [store, id])
  const keepAnchor = useCallback((anchor: RowAnchor) => remember(store, id, { anchor }), [store, id])
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const scroller = useRef<RowScroller>(null)
  const searchBox = useRef<HTMLInputElement>(null)
  const details = usePanelRef()
  const stacked = narrow ?? smallScreen
  const orientation = stacked ? "vertical" : "horizontal"
  const split = useDefaultLayout({ id: `${GRAPH_SPLIT}-${orientation}` })
  const rowPrefix = useId()
  const actions = remoteActions(client, git.run, syncState(refs))
  const busy = !!git.running

  const select = (index: number | null, align: "auto" | "center" = "auto") => {
    setSelectedKey(index === null ? null : keys[index]!)
    if (index !== null) scroller.current?.scrollToIndex(index, { align })
  }
  const exhausted = useSeek(pending !== null ? `reveal:${pending}` : search.query && matches.length === 0 ? `search:${search.caseSensitive}:${search.query}` : null, graph)
  useEffect(() => {
    if (pending === null) return
    const index = keys.indexOf(pending)
    if (index >= 0) { select(index, "center"); setPending(null) }
    else if (exhausted) { if (source.source === "all" && !source.hide_remotes?.length) setPending(null); else setSeeking(true) }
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
  const view = (commit: string, intent?: OpenIntent) => openInTab.commit(worktreeRef, commit, intent)
  const activate = (index: number, intent: OpenIntent) => {
    select(index)
    const commit = graph.items[index]?.commit
    if (commit) { view(commit.id, intent); return }
    const first = keys[index] === selectedKey && detail?.kind === "ready" ? detail.detail.files[0] : undefined
    if (commands && first) commands.openChanges(first, intent)
    else if (details.current?.isCollapsed()) details.current.expand()
  }
  const rows = useStableHandlers({ select: (index: number | null) => select(index), activate })
  const markerLabel = (marker: GraphItem) => marker.row.kind === "incoming" ? `Incoming Changes${graph.upstream ? ` (${graph.upstream.name})` : ""}` : "Outgoing Changes"
  const compareRange = (marker: GraphItem) => {
    const sides = rangeComparison(marker, graph.upstream?.name, states.current)
    return sides && (() => openInTab.compare(worktreeRef, sides.base, sides.head))
  }
  const branch = refs?.current ?? (graph.head && `${DETACHED} ${graph.head.slice(0, SHORT_HASH)}`)
  const position = matchPosition(matches, selected)
  const noMatch = !!search.query && matches.length === 0 && !graph.loading
  const status = graph.error ?? (graph.loading && graph.items.length === 0 ? "Loading history…" : !graph.loading && graph.items.length === 0 ? "No commits yet." : null)

  return <div ref={root} className="@container flex min-h-0 min-w-0 flex-1 flex-col" onKeyDown={event => {
    if ((event.metaKey || event.ctrlKey) && event.key === "f") { event.preventDefault(); searchBox.current?.select() }
  }}>
    <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-1 border-b px-2 py-1">
      <Button variant="ghost" size="xs" className="max-w-40 rounded-sm font-medium" title={GO_TO_HEAD} aria-label={branch ? `${GO_TO_HEAD}: ${branch}` : GO_TO_HEAD}
        disabled={!graph.head} onClick={() => { if (graph.head) setPending(graph.head) }}><GitBranchIcon /><span className="truncate">{branch}</span></Button>
      <SourceMenu source={source} setSource={setSource} refs={refs}>
        <Button variant="ghost" size="xs" className="max-w-48 rounded-sm" aria-label={`Graph source: ${sourceLabel(source)}`}><ListFilterIcon /><span className="truncate">{sourceLabel(source)}</span></Button>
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
      <WorktreeActivity worktree={worktree} />
      {git.running ? <StatusPill size="sm" tone="busy" icon={LoaderCircleIcon} spin label={`${git.running}…`} role="status" className="max-w-48 truncate" />
        : <FetchedNote fetchedAt={refs?.fetched_at ?? null} className="hidden @2xl:inline" />}
      <SyncMenu actions={actions} remotes={refs?.remote_names ?? []} busy={busy} fetchedAt={refs?.fetched_at ?? null} refresh={() => { void git.run("Refresh", async () => undefined) }} />
      <Action label="Toggle Details" onClick={toggleDetails}>{stacked ? <PanelBottomIcon /> : <PanelRightIcon />}</Action>
    </div>
    <GitOutputPanel git={git} />
    <ResizablePanelGroup key={orientation} orientation={orientation} className="min-h-0 flex-1" defaultLayout={split.defaultLayout} onLayoutChanged={split.onLayoutChanged}>
      <ResizablePanel id="commits" minSize="160px" className="flex min-h-0 min-w-0 flex-col">
        <CommitTable label="Commits" items={graph.items} keys={keys} graphs={graphs} graphWidth={graphWidth} columns={columns} setColumns={setColumns}
          selected={selected} select={rows.select} activate={rows.activate} search={search} matches={matchSet}
          markerLabel={markerLabel} actions={commit => commitActions(commit, client, git, setDialog, { worktree: worktreeRef, view: intent => view(commit.id, intent) }, { remotes: refs?.remote_names ?? [], states })} compareRange={compareRange} states={states} more={graph.more} ref={scroller}
          rowId={index => `${rowPrefix}-${index}`} status={status} readAnchor={readAnchor} keepAnchor={keepAnchor}
          footer={graph.shallow && graph.next === null && <ShallowNotice actions={actions} busy={busy} />} />
      </ResizablePanel>
      <ResizableHandle aria-label="Resize commit details" />
      <ResizablePanel id="details" panelRef={details} defaultSize={stacked ? "40%" : "35%"} minSize="200px" collapsible collapsedSize="0px" className="flex min-h-0 min-w-0 flex-col">
        <DetailPane item={item} detail={detail} upstream={graph.upstream?.name ?? null} close={() => select(null)}
          select={commit => setPending(commit)} commands={commands} view={view} sessions={item?.commit ? commitSessions(item.commit.refs, sessions) : []}
          webUrl={selectedCommit?.kind === "ready" ? selectedCommit.value.web_url : null} compare={item && compareRange(item)}
          cards={item?.commit && <CommitCards key={item.commit.id} client={client} tree={worktree} commit={item.commit.id} />} />
      </ResizablePanel>
    </ResizablePanelGroup>
    {dialog && <WorkbenchDialog key={dialog.title} action={dialog} close={() => setDialog(current => current === dialog ? null : current)} />}
  </div>
}
