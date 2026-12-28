import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type RefObject } from "react"
import { ArrowDownIcon, ArrowUpIcon, GitCompareArrowsIcon, XIcon } from "lucide-react"

import { FileTypeIcon } from "#web/components/file-icon"
import { DetailSection } from "#web/components/surfaces/details"
import { Button } from "#web/components/ui/button"
import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import { onMiddleClick, openIntent } from "../../open"
import type { RangeFiles } from "@/workbench/schema"
import { FileViewAction, GRAPH_VIEW, useFileView } from "../file-view"
import { changeRows, changeTitle, toggled, type ChangeRow } from "../model"
import { Action, Chevron, ChevronSpace, FileName, Indent, StatusLetter } from "../parts"
import { changesetFiles, type Changeset, type FileCommands } from "../graph/actions"
import { paint } from "../graph/lanes"
import type { BranchSession } from "../graph/sessions"
import { CommitFacts, CommitMenu, CommitSummary, Linked } from "../commit-facts"
import { ChangedCounts, CommitFileMenu, OPEN_COMPARISON, OpenFileAction, shownNote } from "../graph/row"
import { OVERSCAN, type GraphItem } from "../graph/use-graph"
import { PinnedFolder, StickyBand, useStickyRows } from "../../sticky-band"
import { useVirtualRows } from "../../virtual-rows"

/** A changed-file row's `gap-1`, in pixels. */
const FILE_GAP = 4
/** Where a changed-file row's indent starts, which with `FILE_GAP` puts the first chevron 12px in. */
const FILE_START = 8
/** A changed-file row's `h-[22px]`. */
const FILE_ROW_PX = 22
/** The height of the bar over the files, which stays at the top while they scroll. */
const FILES_BAR_PX = 28
const FOOTER_BUTTON = "w-full rounded-sm pointer-coarse:min-h-11"

type Detail = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; detail: RangeFiles }

const LOADING: Detail = { kind: "loading" }

/** The files of `changeset`, read once and kept while the tab is open. */
export function useChangesetFiles(client: ReturnType<typeof workbenchClient>, changeset: Changeset | null): Detail | null {
  const cache = useRef(new Map<string, Detail>())
  const [ready, setReady] = useState<ReadonlyMap<string, Detail>>(() => new Map())
  const [state, setState] = useState<{ key: string; detail: Detail } | null>(null)
  useEffect(() => {
    if (changeset === null || cache.current.has(changeset.key)) return
    const { key } = changeset
    let live = true
    setState({ key, detail: LOADING })
    changesetFiles(client, changeset).then(detail => {
      cache.current = new Map(cache.current).set(key, { kind: "ready", detail })
      setReady(cache.current)
    }, error => { if (live) setState({ key, detail: { kind: "error", error: errorMessage(error) } }) })
    return () => { live = false }
  }, [client, changeset])
  if (changeset === null) return null
  return ready.get(changeset.key) ?? (state?.key === changeset.key ? state.detail : LOADING)
}

type DetailPaneProps = {
  item: GraphItem | null
  detail: Detail | null
  upstream: string | null
  close: () => void
  select: (id: string) => void
  /** What the selected row's files do, when it has files. */
  commands: FileCommands | null
  /** Opens a commit in a tab of its own. */
  view: (id: string) => void
  /** The selected commit's page on the code host, when it has one. */
  webUrl: string | null
  /** The sessions at work on the selected commit's branches. */
  sessions: readonly BranchSession[]
  /** The board cards of the selected commit, as a row of its details. */
  cards?: ReactNode
  /** Opens the selected incoming or outgoing changes in a compare tab. */
  compare: (() => void) | null
}

/** The selected commit: a header that stays put over its message, details and files, and a footer that opens them. */
export function DetailPane({ item, detail, upstream, close, select, commands, view, webUrl, sessions, cards, compare }: DetailPaneProps) {
  const scroll = useRef<HTMLDivElement>(null)
  if (!item) return <p className="wb-empty">Select a commit to see its details.</p>
  const { commit, row } = item
  const ready = detail?.kind === "ready" ? detail.detail : null
  const files = detail?.kind === "error" ? <p role="alert" className="px-3 text-xs text-destructive">{detail.error}</p>
    : ready && commands ? <Files scroll={scroll} detail={ready} commands={commands} />
    : detail && <p role="status" className="px-3 text-xs text-muted-foreground">Loading files…</p>
  const closeAction = <Action label="Close Details" onClick={close}><XIcon /></Action>
  const first = ready?.files[0]
  const footer = commit ? <Button variant="secondary" size="sm" className={FOOTER_BUTTON} onClick={() => view(commit.id)}>View Commit</Button>
    : first && commands && <Button variant="secondary" size="sm" className={FOOTER_BUTTON} onClick={() => commands.openChanges(first, { keep: true })}>Open All Changes</Button>
  const incoming = row.kind === "incoming"
  const RangeIcon = incoming ? ArrowDownIcon : ArrowUpIcon
  return <section aria-label="Commit details" className="flex min-h-0 flex-1 flex-col text-[13px]">
    <header className="shrink-0 border-b py-2 pr-1 pl-3">
      {commit ? <CommitSummary commit={commit} color={paint(row.color)} actions={<><CommitMenu commit={commit} webUrl={webUrl} verb="Select" go={select} />{closeAction}</>} />
        : <div className="flex min-w-0 items-center gap-2">
          <RangeIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          <h3 className="min-w-0 flex-1 truncate font-semibold">{incoming ? "Incoming Changes" : "Outgoing Changes"}</h3>
          {compare && <Action label={OPEN_COMPARISON} onClick={compare}><GitCompareArrowsIcon /></Action>}
          {closeAction}
        </div>}
    </header>
    <div ref={scroll} data-testid="commit-details-body" className="relative flex min-h-0 flex-1 flex-col gap-3 overflow-auto pb-2">
      <div className="flex flex-col gap-3 px-3 pt-3">
        {commit ? <>
          {commit.body && <p className="break-words whitespace-pre-wrap text-muted-foreground"><Linked text={commit.body} /></p>}
          <DetailSection title="Details"><CommitFacts commit={commit} verb="Select" go={select} origin={item.origin} sessions={sessions}>{cards}</CommitFacts></DetailSection>
        </> : <p className="text-xs text-muted-foreground">{incoming
          ? `Commits on ${upstream ?? "the upstream branch"} that this branch does not have yet. Pull to bring them in.`
          : "Commits on this branch that its upstream does not have yet. Push to share them."}</p>}
      </div>
      {files}
    </div>
    {footer && <footer className="shrink-0 border-t p-2">{footer}</footer>}
  </section>
}

type FileStatsOf = RangeFiles["files"][number]["stats"]

export function FileStats({ stats }: { stats: FileStatsOf }) {
  return stats && <span className="shrink-0 text-xs tabular-nums"><span className="text-(--git-added)">+{stats.additions}</span> <span className="text-destructive">−{stats.deletions}</span></span>
}

/** Where `list` starts in the content of `scroll`, a positioned element,
 * measured again whenever anything in that content changes size. */
function useOffsetIn(scroll: RefObject<HTMLElement | null>, list: RefObject<HTMLElement | null>): number {
  const [offset, setOffset] = useState(0)
  useLayoutEffect(() => {
    const scroller = scroll.current
    const element = list.current
    if (!scroller || !element) return
    const observer = new ResizeObserver(() => setOffset(element.offsetTop))
    for (const child of scroller.children) observer.observe(child)
    return () => observer.disconnect()
  }, [scroll, list])
  return offset
}

type FileLineProps = { row: Extract<ChangeRow, { kind: "file" }>; top: number; tree: boolean; stats: FileStatsOf; commands: FileCommands }

const FileLine = memo(function FileLine({ row, top, tree, stats, commands }: FileLineProps) {
  return <CommitFileMenu file={row} commands={commands}>
    <div role="listitem" tabIndex={0} title={changeTitle(row)} aria-label={`${row.path}, ${row.status}`} onClick={event => commands.openChanges(row, openIntent(event, false))} onDoubleClick={event => commands.openChanges(row, openIntent(event, true))}
      onAuxClick={onMiddleClick(intent => commands.openChanges(row, intent))} onKeyDown={event => { if (event.key === "Enter") commands.openChanges(row, openIntent(event, true)) }}
      style={{ top }} className="group/row absolute left-0 flex h-[22px] w-full min-w-0 cursor-default items-center gap-1 pr-3 text-left outline-none hover:bg-accent focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring">
      <Indent depth={row.depth} start={FILE_START} gap={FILE_GAP} />
      {tree && <ChevronSpace />}
      <FileTypeIcon path={row.path} />
      <FileName row={row} />
      <span className="flex-1" />
      <OpenFileAction path={row.path} commands={commands} />
      <FileStats stats={stats} />
      <StatusLetter status={row.status} />
    </div>
  </CommitFileMenu>
})

type FolderLineProps = { row: Extract<ChangeRow, { kind: "folder" }>; top: number; toggle: (path: string) => void }

const FolderLine = memo(function FolderLine({ row, top, toggle }: FolderLineProps) {
  return <button role="listitem" aria-expanded={row.open} title={row.path} onClick={() => toggle(row.path)} style={{ top }}
    className="absolute left-0 flex h-[22px] w-full min-w-0 cursor-default items-center gap-1 pr-3 text-left hover:bg-accent">
    <Indent depth={row.depth} start={FILE_START} gap={FILE_GAP} />
    <Chevron open={row.open} /><FileTypeIcon path={row.path} folder open={row.open} /><span className="truncate">{row.name}</span>
  </button>
})

/** The changeset's files under their counts, which stay in sight while
 * they scroll. Only the rows in sight of `scroll` are drawn. */
function Files({ scroll, detail, commands }: { scroll: RefObject<HTMLDivElement | null>; detail: RangeFiles; commands: FileCommands }) {
  const [tree, setTree] = useFileView(GRAPH_VIEW)
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set())
  const stats = useMemo(() => new Map(detail.files.map(file => [file.path, file.stats])), [detail.files])
  const rows = useMemo(() => changeRows(detail.files, tree, closed), [detail.files, tree, closed])
  const keys = useMemo(() => rows.map(row => row.path), [rows])
  const depths = useMemo(() => rows.map(row => row.depth), [rows])
  const list = useRef<HTMLDivElement>(null)
  const margin = useOffsetIn(scroll, list)
  const { shown, height } = useVirtualRows(scroll, keys, FILE_ROW_PX, OVERSCAN, margin)
  const sticky = useStickyRows({ scroll, depths, rowHeight: FILE_ROW_PX, margin, inset: FILES_BAR_PX })
  const toggle = (path: string) => setClosed(previous => toggled(previous, path))
  return <div>
    <div data-testid="commit-files-bar" className="sticky top-0 z-10 flex items-center gap-1 border-y bg-background px-3 text-xs" style={{ height: FILES_BAR_PX }}>
      <ChangedCounts detail={detail} />
      <span className="flex-1" />
      <FileViewAction tree={tree} setTree={setTree} />
    </div>
    <StickyBand placement={sticky.placement} rowHeight={FILE_ROW_PX} inset={FILES_BAR_PX}>
      {(index, slot) => {
        const row = rows[index]!
        return <PinnedFolder path={row.path} label={row.name} depth={row.depth} start={FILE_START} indentGap={FILE_GAP} className="gap-1 pr-3"
          onReveal={() => sticky.pin(index, slot)} onFold={() => { toggle(row.path); sticky.pin(index, slot) }} />
      }}
    </StickyBand>
    <div ref={list} role="list" aria-label="Changed files" data-dense className="relative my-1" style={{ height }}>
      {shown.map(item => {
        const row = rows[item.index]!
        const top = item.start - margin
        return <div key={row.path} className="contents" onFocus={event => { if (event.target.matches(":focus-visible")) sticky.reveal(item.index) }}>
          {row.kind === "file"
            ? <FileLine row={row} top={top} tree={tree} stats={stats.get(row.path) ?? null} commands={commands} />
            : <FolderLine row={row} top={top} toggle={toggle} />}
        </div>
      })}
    </div>
    {detail.files.length === 0 && <p className="px-3 text-xs text-muted-foreground">No files changed.</p>}
    {detail.truncated && <p role="note" className="px-3 text-xs text-muted-foreground">{shownNote(detail)}</p>}
  </div>
}
