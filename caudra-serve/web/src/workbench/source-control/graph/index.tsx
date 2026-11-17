import { useEffect, useMemo, useRef, useState } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { ArrowDownIcon, ArrowUpIcon, GitGraphIcon, ListFilterIcon, LocateFixedIcon, RefreshCwIcon } from "lucide-react"

import { CommitCardLine } from "@/board/named-cards"
import { Button } from "@/components/ui/button"
import { DropdownMenuItem } from "@/components/ui/dropdown-menu"
import { WorkbenchDialog, type ActionDialog } from "../../dialogs"
import type { HostedWorkbench } from "../../editors"
import { errorMessage } from "../../model"
import { useOpenInTab } from "../../open"
import type { GitRefs, RangeFiles } from "../../schema"
import { useShownCommit, worktreeRefOf } from "../../use-worktree"
import { FileViewAction, GRAPH_VIEW, useFileView, viewLabel } from "../file-view"
import { changeRows, syncState, toggled, type ChangeRow } from "../model"
import { Action, Section } from "../parts"
import { FetchButton } from "../toolbar"
import { remoteActions, type GitRunner } from "../use-git"
import { useInWorktree } from "../working-tree"
import { changesetFiles, changesetOf, commitActions, fileCommands, type Changeset } from "./actions"
import { refStates } from "./format"
import { laneLines, LANE_WIDTH, ROW_HEIGHT, type RowGraph } from "./lanes"
import { CommitFileRow, CommitFolderRow, CommitRow, FILE_INDENT, GRAPH_ROW, inHoverCard, Lanes, ShallowNotice, shownNote, type LaneLines } from "./row"
import { useGraphSource } from "./graph-source"
import { useGraphRequests } from "./requests"
import { useBranchSessions } from "./session-marks"
import { SourceMenu } from "./source-menu"
import { itemGraph, OVERSCAN, useGraph, useSeek, type GraphCommit, type GraphItem } from "./use-graph"

type Detail = RangeFiles | { error: string }
type Line =
  | { kind: "commit"; key: string; item: GraphItem; graph: RowGraph; changeset: Changeset | null }
  | { kind: "change"; key: string; changeset: Changeset; row: ChangeRow; lanes: LaneLines }
  | { kind: "note"; key: string; text: string; lanes: LaneLines }
  | { kind: "loading"; key: string }

type GraphSectionProps = { hosted: HostedWorkbench; git: GitRunner; refs: GitRefs | null; shown: boolean; open: boolean; toggle: () => void; className?: string }

/** The commit graph: HEAD and its upstream, every branch, or one ref. A
 * click on a commit, or on the incoming or outgoing changes, lists its files
 * below it, and a click on a file opens its change there. The commit the
 * shown tab holds is highlighted, and each time another shows, the graph
 * lists its files and scrolls to it once `shown` and `open`, closing the
 * commit it opened for the one before. */
export function GraphSection({ hosted, git, refs, shown, open, toggle, className }: GraphSectionProps) {
  const { client, workbench, worktree } = hosted
  const openInTab = useOpenInTab()
  const [source, setSource] = useGraphSource(worktreeRefOf(worktree), refs)
  const graph = useGraph(client, source, `${workbench.batch.moved}:${git.generation}`)
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set())
  const current = useShownCommit(worktree)
  const [seen, setSeen] = useState<string | null>(null)
  const [revealing, setRevealing] = useState<string | null>(null)
  const [opened, setOpened] = useState<string | null>(null)
  if (current !== seen) {
    setSeen(current)
    if (current !== null) {
      setRevealing(current)
      if (opened !== null && opened !== current) {
        setExpanded(previous => new Set([...previous].filter(key => key !== opened)))
        setOpened(null)
      }
    }
  }
  const [details, setDetails] = useState<Record<string, Detail>>({})
  const [closed, setClosed] = useState<Record<string, ReadonlySet<string>>>({})
  const [tree, setTree] = useFileView(GRAPH_VIEW)
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const [card, setCard] = useState<string | null>(null)
  const requested = useRef(new Set<string>())
  const scroll = useRef<HTMLDivElement>(null)
  const actions = remoteActions(client, git.run, syncState(refs))
  const requests = useGraphRequests(worktree, workbench.batch.moved)
  const sessions = useBranchSessions(worktree)
  const states = useMemo(() => refStates(refs, requests, sessions), [refs, requests, sessions])
  const busy = !!git.running

  const loadDetail = (changeset: Changeset) => {
    const { key } = changeset
    if (requested.current.has(key)) return
    requested.current.add(key)
    changesetFiles(client, changeset).then(detail => setDetails(previous => ({ ...previous, [key]: detail })), error => {
      requested.current.delete(key)
      setDetails(previous => ({ ...previous, [key]: { error: errorMessage(error) } }))
    })
  }
  const toggleChangeset = (changeset: Changeset) => {
    loadDetail(changeset)
    setExpanded(previous => toggled(previous, changeset.key))
    if (changeset.key === opened) setOpened(null)
  }
  const graphs = useMemo(() => graph.items.map(itemGraph), [graph.items])
  const lines = useMemo(() => {
    const result: Line[] = []
    for (const [index, item] of graph.items.entries()) {
      const { commit, row } = item
      const changeset = changesetOf(item, { head: graph.head, upstream: graph.upstream })
      result.push({ kind: "commit", key: commit?.id ?? `${row.kind}:${index}`, item, graph: graphs[index]!, changeset })
      if (!changeset || !expanded.has(changeset.key)) continue
      const { key } = changeset
      const lanes = { width: LANE_WIDTH * (row.output.length + 1), paths: laneLines(row.output) }
      const detail = details[key]
      if (!detail) result.push({ kind: "note", key: `${key}:loading`, text: "Loading files…", lanes })
      else if ("error" in detail) result.push({ kind: "note", key: `${key}:error`, text: detail.error, lanes })
      else {
        for (const change of changeRows(detail.files, tree, closed[key] ?? new Set())) result.push({ kind: "change", key: `${key}:${change.kind}:${change.path}`, changeset, row: change, lanes })
        if (detail.files.length === 0) result.push({ kind: "note", key: `${key}:empty`, text: "No files changed", lanes })
        if (detail.truncated) result.push({ kind: "note", key: `${key}:truncated`, text: shownNote(detail), lanes })
      }
    }
    if (graph.loading && graph.items.length > 0) result.push({ kind: "loading", key: "loading" })
    return result
  }, [graph.items, graph.loading, graph.head, graph.upstream, graphs, expanded, details, tree, closed])

  const present = useInWorktree(workbench, useMemo(() => lines.flatMap(line => line.kind === "change" && line.row.kind === "file" ? [line.row.path] : []), [lines]))

  const virtualizer = useVirtualizer({ count: lines.length, getScrollElement: () => scroll.current, estimateSize: () => ROW_HEIGHT, overscan: OVERSCAN, getItemKey: index => lines[index]!.key })
  const rendered = virtualizer.getVirtualItems()
  const last = rendered.at(-1)?.index ?? -1
  const { more } = graph
  useEffect(() => { if (open && last >= 0 && last >= lines.length - rendered.length * 2) more() }, [open, last, lines.length, rendered.length, more])

  const visible = shown && open
  const revealIndex = revealing === null ? -1 : lines.findIndex(line => line.kind === "commit" && line.item.commit?.id === revealing)
  const exhausted = useSeek(visible && revealing !== null && revealIndex < 0 ? `reveal:${revealing}` : null, graph)
  useEffect(() => {
    if (!visible || revealing === null) return
    const line = lines[revealIndex]
    if (line?.kind === "commit") {
      const { changeset } = line
      if (changeset && !expanded.has(changeset.key)) {
        loadDetail(changeset)
        setExpanded(previous => new Set(previous).add(changeset.key))
        setOpened(changeset.key)
      }
      virtualizer.scrollToIndex(revealIndex, { align: "center" })
      setRevealing(null)
    } else if (exhausted) setRevealing(null)
  })

  const toggleFolder = (changeset: string, path: string) => setClosed(previous => ({ ...previous, [changeset]: toggled(previous[changeset] ?? new Set(), path) }))
  useEffect(() => {
    const close = () => setCard(null)
    window.addEventListener("blur", close)
    return () => window.removeEventListener("blur", close)
  }, [])
  const cardFor = (id: string) => (open: boolean) => setCard(current => open ? id : current === id ? null : current)
  const goToCurrent = () => {
    const index = lines.findIndex(line => line.kind === "commit" && line.item.commit?.id === graph.head)
    if (index < 0) return
    virtualizer.scrollToIndex(index, { align: "center" })
    requestAnimationFrame(() => scroll.current?.querySelector<HTMLElement>(`[data-commit="${graph.head}"]`)?.focus())
  }
  const lineActions = (commit: GraphCommit) => commitActions(commit, client, git, setDialog, {
    view: () => openInTab.commit(worktreeRefOf(worktree), commit.id),
    showInGraph: () => openInTab.graph(worktreeRefOf(worktree), commit.id),
  }, { remotes: refs?.remote_names ?? [], states })
  const markerLabel = (item: GraphItem) => item.row.kind === "incoming" ? `Incoming Changes${graph.upstream ? ` (${graph.upstream.name})` : ""}` : "Outgoing Changes"

  return <Section title="Graph" open={open} toggle={toggle} className={className} actions={<>
    <Action label="Open Graph" onClick={() => openInTab.graph(worktreeRefOf(worktree))}><GitGraphIcon /></Action>
    <SourceMenu source={source} setSource={setSource} refs={refs} extra={<DropdownMenuItem onSelect={() => setTree(!tree)}>{viewLabel(tree)}</DropdownMenuItem>}><Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="Graph source"><ListFilterIcon /></Button></SourceMenu>
    <Action label="Go to Current History Item" disabled={!graph.head} onClick={goToCurrent}><LocateFixedIcon /></Action>
    <FetchButton actions={actions} remotes={refs?.remote_names ?? []} busy={busy} fetchedAt={refs?.fetched_at ?? null} />
    <Action label="Pull" disabled={busy} onClick={() => { void actions.pull() }}><ArrowDownIcon /></Action>
    <Action label="Push" disabled={busy} onClick={() => { void actions.push() }}><ArrowUpIcon /></Action>
    <Action label="Refresh" disabled={busy} onClick={() => { void git.run("Refresh", async () => undefined) }}><RefreshCwIcon /></Action>
    <FileViewAction tree={tree} setTree={setTree} />
  </>}>
    <div ref={scroll} className="min-h-0 flex-1 overflow-auto overscroll-contain" onScroll={() => setCard(null)}
      onPointerLeave={event => { if (!inHoverCard(event.relatedTarget)) setCard(null) }}
      onBlur={event => { if (!event.currentTarget.contains(event.relatedTarget) && !inHoverCard(event.relatedTarget)) setCard(null) }}>
      {graph.error && <p role="alert" className="wb-error">{graph.error}</p>}
      {graph.loading && graph.items.length === 0 && <p className="wb-empty">Loading history…</p>}
      {!graph.loading && !graph.error && graph.items.length === 0 && <p className="wb-empty">No commits yet.</p>}
      <div role="tree" aria-label="Commit graph" className="relative" style={{ height: virtualizer.getTotalSize() }}>
        {rendered.map(virtual => {
          const line = lines[virtual.index]!
          return <div key={line.key} className="absolute left-0 w-full" style={{ top: virtual.start, height: ROW_HEIGHT }}>
            {line.kind === "commit" ? <CommitRow item={line.item} graph={line.graph} label={markerLabel(line.item)}
              expanded={line.changeset ? expanded.has(line.changeset.key) : undefined} current={line.item.commit?.id === current} toggle={line.changeset ? () => toggleChangeset(line.changeset!) : undefined}
              card={!!line.item.commit && card === line.item.commit.id} setCard={line.item.commit ? cardFor(line.item.commit.id) : undefined}
              detail={line.changeset ? detailOf(details[line.changeset.key]) : undefined} loadDetail={() => { if (line.changeset) loadDetail(line.changeset) }}
              actions={line.item.commit ? lineActions(line.item.commit) : undefined} states={states}
              cards={line.item.commit && <CommitCardLine client={client} tree={worktree} commit={line.item.commit.id} />} />
              : line.kind === "change" ? line.row.kind === "file"
                ? <CommitFileRow row={line.row} lanes={line.lanes} tree={tree} commands={fileCommands(openInTab, worktreeRefOf(worktree), line.changeset, present)} />
                : <CommitFolderRow row={line.row} lanes={line.lanes} toggle={() => toggleFolder(line.changeset.key, line.row.path)} />
              : line.kind === "note" ? <div className={`${GRAPH_ROW} h-[22px] text-xs text-muted-foreground`}><Lanes {...line.lanes} /><span style={{ width: FILE_INDENT }} />{line.text}</div>
              : <div role="status" className="flex h-[22px] items-center gap-2 px-3 text-xs text-muted-foreground"><span className="h-2 w-24 animate-pulse rounded bg-muted" />Loading more…</div>}
          </div>
        })}
      </div>
      {graph.shallow && graph.next === null && <ShallowNotice actions={actions} busy={busy} />}
    </div>
    {dialog && <WorkbenchDialog key={dialog.title} action={dialog} close={() => setDialog(current => current === dialog ? null : current)} />}
  </Section>
}

function detailOf(detail: Detail | undefined): RangeFiles | undefined {
  return detail && !("error" in detail) ? detail : undefined
}
