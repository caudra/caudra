import { useEffect, useMemo, useRef, useState } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { ArrowDownIcon, ArrowUpIcon, CloudDownloadIcon, GitGraphIcon, ListFilterIcon, LocateFixedIcon, RefreshCwIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { DropdownMenuItem } from "@/components/ui/dropdown-menu"
import { WorkbenchDialog, type ActionDialog } from "../../dialogs"
import type { HostedWorkbench } from "../../editors"
import { errorMessage } from "../../model"
import { useOpenInTab } from "../../open"
import type { CommitDetail, GitRefs, GraphQuery } from "../../schema"
import { worktreeRefOf } from "../../use-worktree"
import { FileViewAction, GRAPH_VIEW, useFileView, viewLabel } from "../file-view"
import { changeRows, syncState, type ChangeRow } from "../model"
import { Action, INDENT, Section } from "../parts"
import { gitMoved, remoteActions, type GitRunner } from "../use-git"
import { useInWorktree } from "../working-tree"
import { commitActions, fileCommands } from "./actions"
import { laneLines, LANE_WIDTH, ROW_HEIGHT, rowGraph, type RowGraph } from "./lanes"
import { CommitFileRow, CommitFolderRow, CommitRow, GRAPH_ROW, inHoverCard, Lanes, type LaneLines } from "./row"
import { AUTO_SOURCE, SourceMenu } from "./source-menu"
import { OVERSCAN, useGraph, type GraphItem } from "./use-graph"

const FILE_INDENT = 12

type Detail = CommitDetail | { error: string }
type Line =
  | { kind: "commit"; key: string; item: GraphItem; graph: RowGraph }
  | { kind: "change"; key: string; commit: string; row: ChangeRow; lanes: LaneLines }
  | { kind: "note"; key: string; text: string; lanes: LaneLines }
  | { kind: "loading"; key: string }

/** The commit graph: HEAD and its upstream, every branch, or one ref. A
 * click on a commit lists its files below it, and a click on a file opens
 * its change in that commit. */
export function GraphSection({ hosted, git, refs, open, toggle, className }: { hosted: HostedWorkbench; git: GitRunner; refs: GitRefs | null; open: boolean; toggle: () => void; className?: string }) {
  const { client, workbench, worktree } = hosted
  const openInTab = useOpenInTab()
  const [query, setQuery] = useState<GraphQuery>(AUTO_SOURCE)
  const [moved, setMoved] = useState(workbench.batch.sequence)
  if (moved !== workbench.batch.sequence && gitMoved(workbench.batch)) setMoved(workbench.batch.sequence)
  const graph = useGraph(client, query, `${moved}:${git.generation}`)
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set())
  const [details, setDetails] = useState<Record<string, Detail>>({})
  const [closed, setClosed] = useState<Record<string, ReadonlySet<string>>>({})
  const [tree, setTree] = useFileView(GRAPH_VIEW)
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const [card, setCard] = useState<string | null>(null)
  const requested = useRef(new Set<string>())
  const scroll = useRef<HTMLDivElement>(null)
  const actions = remoteActions(client, git.run, syncState(refs))
  const busy = !!git.running

  const loadDetail = (id: string) => {
    if (requested.current.has(id)) return
    requested.current.add(id)
    client.commitDetail(id).then(detail => setDetails(previous => ({ ...previous, [id]: detail })), error => {
      requested.current.delete(id)
      setDetails(previous => ({ ...previous, [id]: { error: errorMessage(error) } }))
    })
  }
  const toggleCommit = (id: string) => {
    loadDetail(id)
    setExpanded(previous => { const next = new Set(previous); if (!next.delete(id)) next.add(id); return next })
  }
  const graphs = useMemo(() => graph.items.map(item => rowGraph(item.row, item.commit?.parents.length ?? 0)), [graph.items])
  const lines = useMemo(() => {
    const result: Line[] = []
    for (const [index, item] of graph.items.entries()) {
      const { commit, row } = item
      result.push({ kind: "commit", key: commit?.id ?? `${row.kind}:${index}`, item, graph: graphs[index]! })
      if (!commit || !expanded.has(commit.id)) continue
      const lanes = { width: LANE_WIDTH * (row.output.length + 1), paths: laneLines(row.output) }
      const detail = details[commit.id]
      if (!detail) result.push({ kind: "note", key: `${commit.id}:loading`, text: "Loading files…", lanes })
      else if ("error" in detail) result.push({ kind: "note", key: `${commit.id}:error`, text: detail.error, lanes })
      else {
        for (const change of changeRows(detail.files, tree, closed[commit.id] ?? new Set())) result.push({ kind: "change", key: `${commit.id}:${change.kind}:${change.path}`, commit: commit.id, row: change, lanes })
        if (detail.files.length === 0) result.push({ kind: "note", key: `${commit.id}:empty`, text: "No files changed", lanes })
        if (detail.truncated) result.push({ kind: "note", key: `${commit.id}:truncated`, text: "More files changed than shown", lanes })
      }
    }
    if (graph.loading && graph.items.length > 0) result.push({ kind: "loading", key: "loading" })
    return result
  }, [graph.items, graph.loading, graphs, expanded, details, tree, closed])

  const present = useInWorktree(workbench, useMemo(() => lines.flatMap(line => line.kind === "change" && line.row.kind === "file" ? [line.row.path] : []), [lines]))

  const virtualizer = useVirtualizer({ count: lines.length, getScrollElement: () => scroll.current, estimateSize: () => ROW_HEIGHT, overscan: OVERSCAN, getItemKey: index => lines[index]!.key })
  const shown = virtualizer.getVirtualItems()
  const last = shown.at(-1)?.index ?? -1
  const { more } = graph
  useEffect(() => { if (open && last >= 0 && last >= lines.length - shown.length * 2) more() }, [open, last, lines.length, shown.length, more])

  const toggleFolder = (commit: string, path: string) => setClosed(previous => {
    const next = new Set(previous[commit])
    if (!next.delete(path)) next.add(path)
    return { ...previous, [commit]: next }
  })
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
  const markerLabel = (item: GraphItem) => item.row.kind === "incoming" ? `Incoming Changes${graph.upstream ? ` (${graph.upstream.name})` : ""}` : "Outgoing Changes"

  return <Section title="Graph" open={open} toggle={toggle} className={className} actions={<>
    <Action label="Open Graph" onClick={() => openInTab.graph(worktreeRefOf(worktree))}><GitGraphIcon /></Action>
    <SourceMenu query={query} setQuery={setQuery} refs={refs} extra={<DropdownMenuItem onSelect={() => setTree(!tree)}>{viewLabel(tree)}</DropdownMenuItem>}><Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="Graph source"><ListFilterIcon /></Button></SourceMenu>
    <Action label="Go to Current History Item" disabled={!graph.head} onClick={goToCurrent}><LocateFixedIcon /></Action>
    <Action label="Fetch" disabled={busy} onClick={() => { void actions.fetch() }}><CloudDownloadIcon /></Action>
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
        {shown.map(virtual => {
          const line = lines[virtual.index]!
          return <div key={line.key} className="absolute left-0 w-full" style={{ top: virtual.start, height: ROW_HEIGHT }}>
            {line.kind === "commit" ? <CommitRow item={line.item} graph={line.graph} label={markerLabel(line.item)}
              expanded={line.item.commit ? expanded.has(line.item.commit.id) : undefined} toggle={line.item.commit ? () => toggleCommit(line.item.commit!.id) : undefined}
              card={!!line.item.commit && card === line.item.commit.id} setCard={line.item.commit ? cardFor(line.item.commit.id) : undefined}
              detail={line.item.commit ? detailOf(details[line.item.commit.id]) : undefined} loadDetail={() => { if (line.item.commit) loadDetail(line.item.commit.id) }}
              actions={line.item.commit ? commitActions(line.item.commit, client, git, setDialog, () => openInTab.graph(worktreeRefOf(worktree), line.item.commit!.id)) : undefined} />
              : line.kind === "change" ? line.row.kind === "file"
                ? <CommitFileRow row={line.row} lanes={line.lanes} indent={FILE_INDENT + line.row.depth * INDENT} commands={fileCommands(openInTab, worktreeRefOf(worktree), line.commit, present)} />
                : <CommitFolderRow row={line.row} lanes={line.lanes} indent={FILE_INDENT + line.row.depth * INDENT} toggle={() => toggleFolder(line.commit, line.row.path)} />
              : line.kind === "note" ? <div className={`${GRAPH_ROW} h-[22px] text-xs text-muted-foreground`}><Lanes {...line.lanes} /><span style={{ width: FILE_INDENT }} />{line.text}</div>
              : <div role="status" className="flex h-[22px] items-center gap-2 px-3 text-xs text-muted-foreground"><span className="h-2 w-24 animate-pulse rounded bg-muted" />Loading more…</div>}
          </div>
        })}
      </div>
    </div>
    {dialog && <WorkbenchDialog action={dialog} close={() => setDialog(null)} />}
  </Section>
}

function detailOf(detail: Detail | undefined): CommitDetail | undefined {
  return detail && !("error" in detail) ? detail : undefined
}
