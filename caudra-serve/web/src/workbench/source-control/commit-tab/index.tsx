import { useEffect, useEffectEvent, useMemo, useRef, useState } from "react"
import { ChevronLeftIcon, ChevronRightIcon, CopyIcon, FileIcon, GitCompareIcon, GitGraphIcon } from "lucide-react"

import type { TabId, WorktreeTab } from "@/center/model"
import { NearRoot, useNear } from "@/chat/near"
import { FileTypeIcon } from "@/components/file-icon"
import { Button } from "@/components/ui/button"
import { copy } from "@/lib/clipboard"
import { horizontalSwipe, type Point } from "@/lib/edge-swipe"
import { dispatchKey, keyContext, shellContext } from "@/lib/keybindings"
import { useApp } from "@/store"
import { DiffBody, useFileDiff } from "../../diff-body"
import type { HostedWorkbench } from "../../editors"
import { HostedTab } from "../../hosted-tab"
import { useOpenInTab } from "../../open"
import type { CommitDetail } from "../../schema"
import { worktreeRefOf } from "../../use-worktree"
import { OpenOnHostButton, useCommitDetail, type Client } from "../commit-detail"
import { changeTitle, STATUS_NAMES, toggled } from "../model"
import { Action, Chevron, StatusLetter } from "../parts"
import { useGitMoved } from "../use-git"
import { NOT_IN_WORKTREE, useInWorktree } from "../working-tree"
import { fileCommands, type FileCommands } from "../graph/actions"
import { relativeTime } from "../graph/format"
import { paint } from "../graph/lanes"
import { Badge, sum } from "../graph/row"
import { FileStats, Linked, Parents } from "../graph-tab/detail"
import { useCommitNeighbours } from "./history"

/** The height a file's diff holds before it renders, per changed line, up to `MAX_PLACEHOLDER_LINES`. */
const LINE_PX = 20
const MAX_PLACEHOLDER_LINES = 30
/** Lines of context a diff shows around its changes. */
const CONTEXT_LINES = 6
const NEWER_KEY = "arrowleft"
const OLDER_KEY = "arrowright"
const SIDEWAYS_OVERFLOW = new Set(["auto", "scroll"])

type CommitFile = CommitDetail["files"][number]
type CommitTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "commit" }>; shown: boolean; focused: boolean }

/** One commit in a tab: its message, author, parents and refs, then every changed file's diff. */
export default function CommitTab({ id, tab, shown, focused }: CommitTabProps) {
  return <HostedTab id={id} tab={tab}>{hosted => <CommitView id={id} tab={tab} shown={shown} focused={focused} hosted={hosted} />}</HostedTab>
}

/** Whether `target` sits in something under `root` that scrolls sideways, where a swipe scrolls instead. */
function scrollsSideways(target: EventTarget, root: Element): boolean {
  for (let element = target instanceof Element ? target : null; element && element !== root; element = element.parentElement) {
    if (element.scrollWidth > element.clientWidth && SIDEWAYS_OVERFLOW.has(getComputedStyle(element).overflowX)) return true
  }
  return false
}

function CommitView({ id, tab, shown, focused, hosted }: CommitTabProps & { hosted: HostedWorkbench }) {
  const { client, workbench, worktree } = hosted
  const commit = tab.id
  const detail = useCommitDetail(client, commit)
  const neighbours = useCommitNeighbours(client, commit, useGitMoved(workbench.batch), shown)
  const replace = useApp(state => state.replaceCenterTab)
  const openInTab = useOpenInTab()
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null)
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set())
  const swipeStart = useRef<Point | null>(null)
  const files = detail?.kind === "ready" ? detail.value.files : []
  const present = useInWorktree(workbench, useMemo(() => files.map(file => file.path), [files]))
  const worktreeRef = worktreeRefOf(worktree)
  const step = (target: string | null | undefined) => target ? () => replace(id, { ...tab, id: target }) : undefined
  const newer = step(neighbours?.newer)
  const older = step(neighbours?.older)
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
  if (detail?.kind !== "ready") return detail?.kind === "error" ? <p role="alert" className="wb-error">{detail.error}</p> : <p className="wb-empty">Loading commit…</p>
  const commands = fileCommands(openInTab, worktreeRef, { key: commit, revision: detail.value.id }, present)
  const toggle = (path: string) => setClosed(previous => toggled(previous, path))
  return <div ref={setScroller} className="min-h-0 flex-1 overflow-auto overscroll-contain"
    onTouchStart={event => {
      const touch = event.touches.length === 1 ? event.touches[0]! : null
      swipeStart.current = touch && !scrollsSideways(event.target, event.currentTarget) ? { x: touch.clientX, y: touch.clientY } : null
    }}
    onTouchEnd={event => {
      const start = swipeStart.current
      swipeStart.current = null
      const touch = event.changedTouches[0]
      if (!start || !touch || getSelection()?.isCollapsed === false) return
      const direction = horizontalSwipe(start, { x: touch.clientX, y: touch.clientY })
      if (direction) (direction === "left" ? older : newer)?.()
    }}>
    <CommitHeader detail={detail.value} newer={newer} older={older} openParent={parent => openInTab.commit(worktreeRef, parent)} showInGraph={() => openInTab.graph(worktreeRef, detail.value.id)} />
    <NearRoot.Provider value={scroller}>
      {files.map(file => <FileSection key={file.path} file={file} client={client} commands={commands} open={!closed.has(file.path)} toggle={() => toggle(file.path)} />)}
    </NearRoot.Provider>
    {files.length === 0 && <p className="wb-empty">No files changed.</p>}
    {detail.value.truncated && <p role="note" className="px-3 py-2 text-xs text-muted-foreground">This commit changed more files than are shown here.</p>}
  </div>
}

type CommitHeaderProps = { detail: CommitDetail; newer?: () => void; older?: () => void; openParent: (id: string) => void; showInGraph: () => void }

function CommitHeader({ detail, newer, older, openParent, showInGraph }: CommitHeaderProps) {
  const count = detail.files.length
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
    </dl>
    {detail.refs.length > 0 && <div className="flex flex-wrap gap-1">{detail.refs.map(ref => <Badge key={`${ref.kind}:${ref.name}`} reference={ref} color={paint("current")} />)}</div>}
    <div className="flex flex-wrap items-center gap-2 text-xs">
      <span className="flex items-center">
        <Action label="Newer Commit (←)" disabled={!newer} onClick={newer}><ChevronLeftIcon /></Action>
        <Action label="Older Commit (→)" disabled={!older} onClick={older}><ChevronRightIcon /></Action>
      </span>
      <span className="font-semibold">{count} {count === 1 ? "file" : "files"} changed</span>
      <span className="text-(--git-added)">+{sum(detail, "additions")}</span>
      <span className="text-destructive">−{sum(detail, "deletions")}</span>
      <span className="flex-1" />
      <Button variant="outline" size="xs" onClick={showInGraph}><GitGraphIcon />Show in Graph</Button>
      {detail.web_url && <OpenOnHostButton url={detail.web_url} />}
    </div>
  </header>
}

type FileSectionProps = { file: CommitFile; client: Client; commands: FileCommands; open: boolean; toggle: () => void }

/** A changed file under a header that folds it away. Its diff is read and
 * drawn once it nears the view, and stays drawn. */
function FileSection({ file, client, commands, open, toggle }: FileSectionProps) {
  const { ref, near } = useNear<HTMLElement>()
  const [seen, setSeen] = useState(false)
  if (near && !seen) setSeen(true)
  const shown = seen && open
  const diff = useFileDiff(client, shown ? { path: file.path, from: file.from, target: "commit", revision: commands.revision } : null)
  const lines = (file.stats?.additions ?? 0) + (file.stats?.deletions ?? 0) + CONTEXT_LINES
  return <section ref={ref} aria-label={changeTitle(file)} className="border-b">
    <div className="group/row sticky top-0 z-10 flex h-8 items-center gap-1.5 border-b bg-background pr-2 pl-1 text-[13px]">
      <button aria-expanded={open} title={changeTitle(file)} onClick={toggle} className="flex h-full min-w-0 flex-1 items-center gap-1.5 text-left">
        <Chevron open={open} />
        <FileTypeIcon path={file.path} />
        <span className="min-w-0 truncate font-mono text-xs">{changeTitle(file)}</span>
      </button>
      <span className="shrink-0 text-xs text-muted-foreground">{STATUS_NAMES[file.status]}</span>
      <FileStats stats={file.stats} />
      <StatusLetter status={file.status} />
      <Action label="Open File" reason={commands.present(file.path) ? null : NOT_IN_WORKTREE} onClick={() => commands.openFile(file.path)}><FileIcon /></Action>
      <Action label="Open Changes" onClick={() => commands.openChanges(file, true)}><GitCompareIcon /></Action>
    </div>
    {open && <div className="flex flex-col" style={shown ? undefined : { minHeight: Math.min(lines, MAX_PLACEHOLDER_LINES) * LINE_PX }}>
      {shown && <DiffBody path={file.path} diff={diff} fit />}
    </div>}
  </section>
}
