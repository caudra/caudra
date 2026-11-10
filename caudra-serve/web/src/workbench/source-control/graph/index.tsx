import { useEffect, useMemo, useRef, useState } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { ArrowDownIcon, ArrowUpIcon, CloudDownloadIcon, ListFilterIcon, LocateFixedIcon, RefreshCwIcon } from "lucide-react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSeparator, DropdownMenuSub,
  DropdownMenuSubContent, DropdownMenuSubTrigger, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { copyText } from "@/lib/clipboard"
import { WorkbenchDialog, type ActionDialog } from "../../dialogs"
import type { HostedWorkbench } from "../../editors"
import { errorMessage, SHORT_HASH } from "../../model"
import { useOpenInTab } from "../../open"
import type { CommitDetail, GitRefs, GraphQuery } from "../../schema"
import { worktreeRefOf } from "../../use-worktree"
import { syncState } from "../model"
import { Action, Section } from "../parts"
import { gitMoved, remoteActions, type GitRunner } from "../use-git"
import { laneLines, LANE_WIDTH, ROW_HEIGHT, rowGraph, type GraphPath, type RowGraph } from "./lanes"
import { CommitFileRow, CommitRow, GRAPH_ROW, Lanes, type CommitActions } from "./row"
import { useGraph, type GraphCommit, type GraphItem } from "./use-graph"

const OVERSCAN = 10
const FILE_INDENT = 12
const AUTO = "auto"
const ALL = "all"

type Detail = CommitDetail | { error: string }
type Line =
  | { kind: "commit"; key: string; item: GraphItem; graph: RowGraph }
  | { kind: "file"; key: string; commit: string; file: CommitDetail["files"][number]; lanes: { width: number; paths: GraphPath[] } }
  | { kind: "note"; key: string; text: string; lanes: { width: number; paths: GraphPath[] } }
  | { kind: "loading"; key: string }

function sourceValue(query: GraphQuery): string {
  return query.source === "ref" ? `ref:${query.ref}` : query.source ?? AUTO
}

function sourceQuery(value: string): GraphQuery {
  return value.startsWith("ref:") ? { source: "ref", ref: value.slice("ref:".length) } : { source: value === ALL ? ALL : AUTO }
}

/** The commit graph: HEAD and its upstream, every branch, or one ref. A
 * click on a commit lists its files below it, and a click on a file opens
 * its change in that commit. */
export function GraphSection({ hosted, git, refs, open, toggle, className }: { hosted: HostedWorkbench; git: GitRunner; refs: GitRefs | null; open: boolean; toggle: () => void; className?: string }) {
  const { client, workbench, worktree } = hosted
  const openInTab = useOpenInTab()
  const [query, setQuery] = useState<GraphQuery>({ source: AUTO })
  const [moved, setMoved] = useState(workbench.batch.sequence)
  if (moved !== workbench.batch.sequence && gitMoved(workbench.batch)) setMoved(workbench.batch.sequence)
  const graph = useGraph(client, query, `${moved}:${git.generation}`)
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set())
  const [details, setDetails] = useState<Record<string, Detail>>({})
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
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
        for (const file of detail.files) result.push({ kind: "file", key: `${commit.id}:${file.path}`, commit: commit.id, file, lanes })
        if (detail.files.length === 0) result.push({ kind: "note", key: `${commit.id}:empty`, text: "No files changed", lanes })
        if (detail.truncated) result.push({ kind: "note", key: `${commit.id}:truncated`, text: "More files changed than shown", lanes })
      }
    }
    if (graph.loading && graph.items.length > 0) result.push({ kind: "loading", key: "loading" })
    return result
  }, [graph.items, graph.loading, graphs, expanded, details])

  const virtualizer = useVirtualizer({ count: lines.length, getScrollElement: () => scroll.current, estimateSize: () => ROW_HEIGHT, overscan: OVERSCAN, getItemKey: index => lines[index]!.key })
  const shown = virtualizer.getVirtualItems()
  const last = shown.at(-1)?.index ?? -1
  const { more } = graph
  useEffect(() => { if (open && last >= 0 && last >= lines.length - shown.length * 2) more() }, [open, last, lines.length, shown.length, more])

  const goToCurrent = () => {
    const index = lines.findIndex(line => line.kind === "commit" && line.item.commit?.id === graph.head)
    if (index < 0) return
    virtualizer.scrollToIndex(index, { align: "center" })
    requestAnimationFrame(() => scroll.current?.querySelector<HTMLElement>(`[data-commit="${graph.head}"]`)?.focus())
  }
  const commitActions = (commit: GraphCommit): CommitActions => {
    const short = commit.id.slice(0, SHORT_HASH)
    const copy = (text: string, what: string) => { void copyText(text).then(() => toast(`${what} copied`)).catch(() => toast.error(`Could not copy the ${what.toLowerCase()}`)) }
    return {
      copyId: () => copy(commit.id, "Commit ID"),
      copyMessage: () => copy([commit.summary, commit.body].filter(Boolean).join("\n\n"), "Message"),
      checkout: () => setDialog({
        title: `Check out ${short}?`, description: "HEAD moves to this commit, detached from any branch. Commits made there belong to no branch until you create one.", action: "Checkout",
        run: async () => { await git.run(`Checkout ${short}`, () => client.checkoutDetached(commit.id)) },
      }),
      branch: () => setDialog({
        title: "Create branch", description: `The new branch starts at ${short} and becomes the checked-out branch.`, action: "Create Branch", initial: "", label: "Branch name",
        run: async name => { await git.run(`Create branch ${name}`, () => client.createBranch(name, commit.id)) },
      }),
      tag: () => setDialog({
        title: "Create tag", description: `The tag names ${short}. With a message, it is an annotated tag.`, action: "Create Tag", initial: "", label: "Tag name", note: "Tag message (optional)",
        run: async (name, message) => { await git.run(`Create tag ${name}`, () => client.tag({ name, id: commit.id, ...message.trim() ? { message: message.trim() } : {} })) },
      }),
      cherryPick: () => setDialog({
        title: `Cherry-pick ${short}?`, description: `${commit.summary} is applied on top of the checked-out branch as a new commit.`, action: "Cherry Pick",
        run: async () => { await git.run(`Cherry-pick ${short}`, () => client.cherryPick(commit.id)) },
      }),
    }
  }
  const markerLabel = (item: GraphItem) => item.row.kind === "incoming" ? `Incoming Changes${graph.upstream ? ` (${graph.upstream.name})` : ""}` : "Outgoing Changes"

  return <Section title="Graph" open={open} toggle={toggle} className={className} actions={<>
    <DropdownMenu>
      <DropdownMenuTrigger asChild><Button variant="ghost" size="icon-xs" className="rounded-sm" aria-label="Graph source"><ListFilterIcon /></Button></DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-56">
        <DropdownMenuRadioGroup value={sourceValue(query)} onValueChange={value => setQuery(sourceQuery(value))}>
          <DropdownMenuRadioItem value={AUTO}>Auto</DropdownMenuRadioItem>
          <DropdownMenuRadioItem value={ALL}>All Branches</DropdownMenuRadioItem>
          <DropdownMenuSeparator />
          <DropdownMenuSub>
            <DropdownMenuSubTrigger disabled={!refs}>Branch</DropdownMenuSubTrigger>
            <DropdownMenuSubContent className="max-h-80 max-w-72 overflow-auto">
              <DropdownMenuRadioGroup value={sourceValue(query)} onValueChange={value => setQuery(sourceQuery(value))}>
                {[...refs?.branches ?? [], ...refs?.remotes ?? []].map(branch => <DropdownMenuRadioItem key={branch.name} value={`ref:${branch.name}`}><span className="truncate">{branch.name}</span></DropdownMenuRadioItem>)}
              </DropdownMenuRadioGroup>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
    <Action label="Go to Current History Item" disabled={!graph.head} onClick={goToCurrent}><LocateFixedIcon /></Action>
    <Action label="Fetch" disabled={busy} onClick={() => { void actions.fetch() }}><CloudDownloadIcon /></Action>
    <Action label="Pull" disabled={busy} onClick={() => { void actions.pull() }}><ArrowDownIcon /></Action>
    <Action label="Push" disabled={busy} onClick={() => { void actions.push() }}><ArrowUpIcon /></Action>
    <Action label="Refresh" disabled={busy} onClick={() => { void git.run("Refresh", async () => undefined) }}><RefreshCwIcon /></Action>
  </>}>
    <div ref={scroll} className="min-h-0 flex-1 overflow-auto overscroll-contain">
      {graph.error && <p role="alert" className="wb-error">{graph.error}</p>}
      {graph.loading && graph.items.length === 0 && <p className="wb-empty">Loading history…</p>}
      {!graph.loading && !graph.error && graph.items.length === 0 && <p className="wb-empty">No commits yet.</p>}
      <div role="tree" aria-label="Commit graph" className="relative" style={{ height: virtualizer.getTotalSize() }}>
        {shown.map(virtual => {
          const line = lines[virtual.index]!
          return <div key={line.key} className="absolute left-0 w-full" style={{ top: virtual.start, height: ROW_HEIGHT }}>
            {line.kind === "commit" ? <CommitRow item={line.item} graph={line.graph} label={markerLabel(line.item)}
              expanded={line.item.commit ? expanded.has(line.item.commit.id) : undefined} toggle={line.item.commit ? () => toggleCommit(line.item.commit!.id) : undefined}
              detail={line.item.commit ? detailOf(details[line.item.commit.id]) : undefined} loadDetail={() => { if (line.item.commit) loadDetail(line.item.commit.id) }}
              actions={line.item.commit ? commitActions(line.item.commit) : undefined} />
              : line.kind === "file" ? <CommitFileRow file={line.file} lanes={line.lanes} depth={FILE_INDENT}
                open={pin => openInTab.diff(worktreeRefOf(worktree), line.file.path, "commit", { pin, revision: line.commit })} />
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
