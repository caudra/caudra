import { useContext, useEffect, useEffectEvent, useLayoutEffect, useMemo, useState, type ReactNode } from "react"
import { cn } from "cn"
import { ChevronLeftIcon, ChevronRightIcon, CopyIcon, FileIcon, GitCompareIcon, GitGraphIcon } from "lucide-react"

import { CommitCards } from "#web/board/named-cards"
import type { TabId, WorktreeTab } from "@/center/model"
import { NearRoot, useNear, useNearOf } from "#web/chat/near"
import { useMountTurn } from "#web/diff/mount-queue"
import { PageHeld } from "#web/diff/anchor"
import { DiffPending } from "#web/diff/pending"
import { diffHeight } from "#web/diff/sizes"
import { FileTypeIcon } from "#web/components/file-icon"
import { Button } from "#web/components/ui/button"
import { copy } from "#web/lib/clipboard"
import { dispatchKey, keyContext, shellContext } from "#web/lib/keybindings"
import { useSwipePager } from "#web/lib/swipe-pager"
import { language } from "#web/workbench/language"
import { useApp } from "@/store"
import { DiffBody, useFileDiff } from "../../diff-body"
import type { HostedWorkbench } from "../../editors"
import { HostedTab } from "../../hosted-tab"
import { useOpenInTab } from "../../open"
import type { CommitDetail, DiffQuery } from "@/workbench/schema"
import { worktreeRefOf } from "../../use-worktree"
import { commitDetail, OpenOnHostButton, useCommitDetail, type Client } from "../commit-detail"
import { changeTitle, STATUS_NAMES, toggled } from "../model"
import { Action, Chevron, StatusLetter } from "../parts"
import { NOT_IN_WORKTREE, useInWorktree } from "../working-tree"
import { fileCommands, type FileCommands } from "../graph/actions"
import { relativeTime } from "../graph/format"
import { useGraphSource } from "../graph/graph-source"
import { paint } from "../graph/lanes"
import { Badge, ChangedCounts, shownNote } from "../graph/row"
import { originTarget } from "../graph/origin"
import { useBranchSessions } from "../graph/session-marks"
import { commitSessions, type BranchSession } from "../graph/sessions"
import { FileStats, Linked, OriginRow, Parents, SessionsRow } from "../graph-tab/detail"
import { PageHold } from "./hold"
import { useCommitNeighbours } from "./history"

/** How far outside the view, in pixels, a file's diff and syntax start loading and its header
 * draws its counts and buttons, ahead of `NEAR_MARGIN`, where its diff draws. */
const READ_MARGIN_PX = 1500
/** Lines of context a diff shows around its changes. */
const CONTEXT_LINES = 6
const NEWER_KEY = "arrowleft"
const OLDER_KEY = "arrowright"
const NOOP = () => undefined
/** A peeking page's file rows: they look as they will and do nothing. */
const PEEK_COMMANDS: RowCommands = { present: () => true, openFile: NOOP, openChanges: NOOP }

type CommitFile = CommitDetail["files"][number]
type CommitTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "commit" }>; shown: boolean; focused: boolean }
type RowCommands = Pick<FileCommands, "present" | "openFile" | "openChanges">

/** One commit in a tab: its message, author, parents and refs, then every changed file's diff. */
export default function CommitTab({ id, tab, shown, focused }: CommitTabProps) {
  return <HostedTab id={id} tab={tab}>{hosted => <CommitView id={id} tab={tab} shown={shown} focused={focused} hosted={hosted} />}</HostedTab>
}

function CommitView({ id, tab, shown, focused, hosted }: CommitTabProps & { hosted: HostedWorkbench }) {
  const { client, workbench, worktree } = hosted
  const commit = tab.id
  const detail = useCommitDetail(client, commit)
  const worktreeRef = worktreeRefOf(worktree)
  const [source] = useGraphSource(worktreeRef, null)
  const neighbours = useCommitNeighbours(client, commit, workbench.batch.moved, source, shown)
  const branchSessions = useBranchSessions(worktree)
  const replace = useApp(state => state.replaceCenterTab)
  const openInTab = useOpenInTab()
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null)
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set())
  const files = detail?.kind === "ready" ? detail.value.files : []
  const present = useInWorktree(workbench, useMemo(() => files.map(file => file.path), [files]))
  const step = (target: string | null | undefined) => target ? () => replace(id, { ...tab, id: target }) : undefined
  const newer = step(neighbours?.newer)
  const older = step(neighbours?.older)
  const { surface, track, peeking } = useSwipePager({ previous: !!newer, next: !!older, onTurn: to => (to === "previous" ? newer : older)?.() })
  const onKey = useEffectEvent((event: KeyboardEvent) => {
    if (event.target !== document.body && !(event.target instanceof Node && scroller?.contains(event.target))) return
    dispatchKey(event, [
      { id: "newer-commit", keys: NEWER_KEY, label: "Newer commit", when: shellContext, run: newer },
      { id: "older-commit", keys: OLDER_KEY, label: "Older commit", when: shellContext, run: older },
    ], keyContext(event.target, true), false)
  })
  useEffect(() => {
    if (!focused) return
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [focused])
  const [hold] = useState(() => new PageHold())
  useEffect(() => scroller ? hold.attach(scroller) : undefined, [scroller, hold])
  useEffect(() => {
    if (!shown) return
    for (const neighbour of [neighbours?.newer, neighbours?.older]) if (neighbour) commitDetail(client, neighbour).catch(NOOP)
  }, [client, shown, neighbours?.newer, neighbours?.older])
  if (detail?.kind !== "ready") return detail?.kind === "error" ? <p role="alert" className="wb-error">{detail.error}</p> : <p className="wb-empty">Loading commit…</p>
  const commands = fileCommands(openInTab, worktreeRef, { key: commit, revision: detail.value.id }, present)
  const toggle = (path: string) => setClosed(previous => toggled(previous, path))
  return <div {...surface} data-testid="commit-pager" className="relative flex min-h-0 min-w-0 flex-1 touch-pan-y touch-pinch-zoom overflow-hidden">
    <div ref={track} className="relative flex min-h-0 min-w-0 flex-1 flex-col">
      <div ref={setScroller} className="min-h-0 flex-1 touch-pan-y touch-pinch-zoom overflow-auto overscroll-contain [overflow-anchor:none]">
        <CommitHeader detail={detail.value} client={client} sessions={commitSessions(detail.value.refs, branchSessions)} newer={newer} older={older} openParent={parent => openInTab.commit(worktreeRef, parent)} showInGraph={() => openInTab.graph(worktreeRef, detail.value.id)}
          cards={<CommitCards client={client} tree={worktree} commit={detail.value.id} />} />
        <NearRoot.Provider value={scroller}>
          <PageHeld value={hold}>
            {files.map(file => <FileSection key={file.path} file={file} client={client} commands={commands} open={!closed.has(file.path)} toggle={() => toggle(file.path)} />)}
          </PageHeld>
        </NearRoot.Provider>
        {files.length === 0 && <p className="wb-empty">No files changed.</p>}
        {detail.value.truncated && <p role="note" className="px-3 py-2 text-xs text-muted-foreground">{shownNote(detail.value)}</p>}
      </div>
      {peeking && neighbours?.newer && <CommitPeek client={client} id={neighbours.newer} className="right-full border-r" />}
      {peeking && neighbours?.older && <CommitPeek client={client} id={neighbours.older} className="left-full border-l" />}
    </div>
  </div>
}

/** The top of commit `id`'s page beside the one a finger drags, as it will
 * show once the page turns to it, before its diffs load. */
function CommitPeek({ client, id, className }: { client: Client; id: string; className: string }) {
  const detail = useCommitDetail(client, id)
  return <div inert aria-hidden data-testid="commit-peek" className={cn("absolute inset-y-0 w-full overflow-hidden bg-background", className)}>
    {detail?.kind !== "ready" ? <p className="wb-empty">Loading commit…</p> : <>
      <CommitHeader detail={detail.value} client={client} sessions={[]} newer={NOOP} older={NOOP} openParent={NOOP} showInGraph={NOOP} />
      {detail.value.files.map(file => <section key={file.path} className="border-b">
        <FileRow file={file} open full toggle={NOOP} commands={PEEK_COMMANDS} />
        <div style={{ minHeight: placeholderHeight(file) }} />
      </section>)}
      {detail.value.files.length === 0 && <p className="wb-empty">No files changed.</p>}
    </>}
  </div>
}

type CommitHeaderProps = {
  detail: CommitDetail
  client: Client
  sessions: readonly BranchSession[]
  newer?: () => void
  older?: () => void
  openParent: (id: string) => void
  showInGraph: () => void
  /** The board cards that name the commit, as rows of its details. */
  cards?: ReactNode
}

function CommitHeader({ detail, client, sessions, newer, older, openParent, showInGraph, cards }: CommitHeaderProps) {
  return <header aria-label="Commit" className="space-y-3 border-b p-4 text-[13px]">
    <div>
      <h2 className="text-base font-semibold break-words whitespace-pre-wrap"><Linked text={detail.summary} /></h2>
      {detail.body && <p className="mt-2 break-words whitespace-pre-wrap text-muted-foreground"><Linked text={detail.body} /></p>}
    </div>
    <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
      <dt className="text-muted-foreground">Author</dt>
      <dd className="min-w-0 truncate">{detail.author} <a className="text-muted-foreground hover:underline" href={`mailto:${detail.email}`}>&lt;{detail.email}&gt;</a></dd>
      <dt className="text-muted-foreground">Date</dt>
      <dd>{new Date(detail.committed * 1000).toLocaleString()} <span className="text-muted-foreground">({relativeTime(detail.committed)})</span></dd>
      <dt className="text-muted-foreground">Commit</dt>
      <dd className="flex min-w-0 items-center gap-1">
        <code className="min-w-0 truncate font-mono">{detail.id}</code>
        <Action label="Copy Commit ID" onClick={() => copy(detail.id, "Commit ID")}><CopyIcon /></Action>
      </dd>
      {detail.parents.length > 0 && <>
        <dt className="text-muted-foreground">{detail.parents.length === 1 ? "Parent" : "Parents"}</dt>
        <dd className="flex flex-wrap items-center gap-2"><Parents parents={detail.parents} boundary={detail.boundary} verb="Open" go={openParent} /></dd>
      </>}
      <OriginRow origin={detail.origin ? originTarget(detail.origin, client) : undefined} />
      <SessionsRow sessions={sessions} />
      {cards}
    </dl>
    {detail.refs.length > 0 && <div className="flex flex-wrap gap-1">{detail.refs.map(ref => <Badge key={`${ref.kind}:${ref.name}`} reference={ref} color={paint("current")} />)}</div>}
    <div className="flex flex-wrap items-center gap-2 text-xs">
      <span className="flex items-center">
        <Action label="Newer Commit (←)" disabled={!newer} onClick={newer}><ChevronLeftIcon /></Action>
        <Action label="Older Commit (→)" disabled={!older} onClick={older}><ChevronRightIcon /></Action>
      </span>
      <ChangedCounts detail={detail} />
      <span className="flex-1" />
      <Button variant="outline" size="xs" onClick={showInGraph}><GitGraphIcon />Show in Graph</Button>
      {detail.web_url && <OpenOnHostButton url={detail.web_url} />}
    </div>
  </header>
}

type FileSectionProps = { file: CommitFile; client: Client; commands: FileCommands; open: boolean; toggle: () => void }

/** The height a file's diff holds until it draws: its changed lines and their context. */
const placeholderHeight = (file: CommitFile) => diffHeight((file.stats?.additions ?? 0) + (file.stats?.deletions ?? 0) + 2 * CONTEXT_LINES)

/** A changed file under a header that folds it away. Its diff is read once
 * it nears the view and drawn once nearer, in its turn among the files
 * that came near together, and stays drawn. */
function FileSection({ file, client, commands, open, toggle }: FileSectionProps) {
  const { ref, element, near: approaching } = useNear<HTMLElement>(`${READ_MARGIN_PX}px`)
  const near = useNearOf(element)
  const root = useContext(NearRoot)
  const [approached, setApproached] = useState(false)
  const [seen, setSeen] = useState(false)
  if (approaching && !approached) setApproached(true)
  useLayoutEffect(() => { if (element && withinView(element, root, READ_MARGIN_PX)) setApproached(true) }, [element, root])
  if (near && !seen) setSeen(true)
  const read = approached && open
  const query: DiffQuery = { path: file.path, from: file.from, target: "commit", revision: commands.revision }
  const diff = useFileDiff(client, read ? query : null)
  useEffect(() => { if (read) void language(file.path) }, [read, file.path])
  const drawn = useMountTurn(element, seen && open && diff.kind !== "loading")
  const reserve = placeholderHeight(file)
  return <section ref={ref} aria-label={changeTitle(file)} className="border-b">
    <FileRow file={file} open={open} toggle={toggle} commands={commands} full={approached} />
    {open && <div className="flex flex-col" style={drawn ? undefined : { minHeight: reserve }}>
      {drawn ? <DiffBody path={file.path} diff={diff} origin={{ client, query }} fit reserve={reserve} /> : seen && <DiffPending reserve={reserve} />}
    </div>}
  </section>
}

/** Whether `element` lies within `margin` pixels of the part of `root`, or of the window, in view. */
function withinView(element: Element, root: Element | null, margin: number) {
  const box = element.getBoundingClientRect()
  const view = root?.getBoundingClientRect() ?? { top: 0, bottom: innerHeight }
  return box.bottom >= view.top - margin && box.top <= view.bottom + margin
}

/** A file's header. Until it is `full`, far from the view, it leaves out its counts and buttons,
 * so a commit of many files opens without drawing them all. */
function FileRow({ file, open, toggle, commands, full }: { file: CommitFile; open: boolean; toggle: () => void; commands: RowCommands; full: boolean }) {
  return <div className="group/row sticky top-0 z-10 flex h-8 items-center gap-1.5 border-b bg-background pr-2 pl-1 text-[13px]">
    <button aria-expanded={open} title={changeTitle(file)} onClick={toggle} className="flex h-full min-w-0 flex-1 items-center gap-1.5 text-left">
      <Chevron open={open} />
      <FileTypeIcon path={file.path} />
      <span className="min-w-0 truncate font-mono text-xs">{changeTitle(file)}</span>
    </button>
    <span className="shrink-0 text-xs text-muted-foreground">{STATUS_NAMES[file.status]}</span>
    {full && <>
      <FileStats stats={file.stats} />
      <StatusLetter status={file.status} />
      <Action label="Open File" reason={commands.present(file.path) ? null : NOT_IN_WORKTREE} onClick={() => commands.openFile(file.path)}><FileIcon /></Action>
      <Action label="Open Changes" onClick={() => commands.openChanges(file, { keep: true })}><GitCompareIcon /></Action>
    </>}
  </div>
}
