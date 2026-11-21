import { useEffect, useRef, useState, type ReactNode } from "react"
import { CopyIcon, XIcon } from "lucide-react"

import { FileTypeIcon } from "#web/components/file-icon"
import { Button } from "#web/components/ui/button"
import { copy } from "#web/lib/clipboard"
import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import { SHORT_HASH } from "@/workbench/model"
import { onMiddleClick, openIntent } from "../../open"
import type { RangeFiles } from "@/workbench/schema"
import { OpenOnHostButton } from "../commit-detail"
import { FileViewAction, GRAPH_VIEW, useFileView } from "../file-view"
import { changeRows, changeTitle, toggled } from "../model"
import { Action, Chevron, ChevronSpace, FileName, Indent, StatusLetter } from "../parts"
import { changesetFiles, type Changeset, type FileCommands } from "../graph/actions"
import { relativeTime } from "../graph/format"
import { paint } from "../graph/lanes"
import { OriginChip, type OriginTarget } from "#web/sessions/origin-chip"
import { SessionLines } from "../graph/session-marks"
import type { BranchSession } from "../graph/sessions"
import { Badge, ChangedCounts, CommitFileMenu, OpenFileAction, shownNote } from "../graph/row"
import type { GraphItem } from "../graph/use-graph"

const URL_PATTERN = /(https?:\/\/[^\s<>()]+)/
/** What a parent past a shallow clone's edge reads, in place of a link. */
export const NOT_CLONED = "(not in this shallow clone)"
export const ACTIVE_SESSIONS = "Active sessions"
/** A changed-file row's `gap-1`, in pixels. */
const FILE_GAP = 4
/** Where a changed-file row's indent starts, which with `FILE_GAP` puts the first chevron 12px in. */
const FILE_START = 8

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

/** `text` with its web addresses as links. */
export function Linked({ text }: { text: string }) {
  return text.split(URL_PATTERN).map((part, index) => index % 2 === 1
    ? <a key={index} href={part} target="_blank" rel="noreferrer" className="text-primary underline-offset-2 hover:underline">{part}</a>
    : part)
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
}

/** The selected commit: its message, author, date, hash, parents, refs and files. */
export function DetailPane({ item, detail, upstream, close, select, commands, view, webUrl, sessions, cards }: DetailPaneProps) {
  if (!item) return <p className="wb-empty">Select a commit to see its details.</p>
  const { commit, row } = item
  const header = (title: string) => <div className="flex h-8 shrink-0 items-center gap-1 border-b pr-1 pl-3">
    <span className="min-w-0 flex-1 truncate text-xs font-semibold">{title}</span>
    <Action label="Close Details" onClick={close}><XIcon /></Action>
  </div>
  const files = detail?.kind === "error" ? <p role="alert" className="text-xs text-destructive">{detail.error}</p>
    : detail?.kind === "ready" && commands ? <Files detail={detail.detail} commands={commands} view={commit ? () => view(commit.id) : undefined} />
    : detail && <p role="status" className="text-xs text-muted-foreground">Loading files…</p>
  if (!commit) {
    const incoming = row.kind === "incoming"
    return <section aria-label="Commit details" className="flex min-h-0 flex-1 flex-col">
      {header(incoming ? "Incoming Changes" : "Outgoing Changes")}
      <div className="min-h-0 flex-1 space-y-3 overflow-auto p-3 text-[13px]">
        <p className="text-xs text-muted-foreground">{incoming
          ? `Commits on ${upstream ?? "the upstream branch"} that this branch does not have yet. Pull to bring them in.`
          : "Commits on this branch that its upstream does not have yet. Push to share them."}</p>
        {files}
      </div>
    </section>
  }
  const color = paint(row.color)
  const date = new Date(commit.committed * 1000)
  return <section aria-label="Commit details" className="flex min-h-0 flex-1 flex-col">
    {header(`Commit ${commit.id.slice(0, SHORT_HASH)}`)}
    <div className="min-h-0 flex-1 space-y-3 overflow-auto p-3 text-[13px]">
      <div className="max-h-60 overflow-auto">
        <p className="font-semibold break-words whitespace-pre-wrap"><Linked text={commit.summary} /></p>
        {commit.body && <p className="mt-2 break-words whitespace-pre-wrap text-muted-foreground"><Linked text={commit.body} /></p>}
      </div>
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
        <dt className="text-muted-foreground">Author</dt>
        <dd className="min-w-0 truncate">{commit.author} <a className="text-muted-foreground hover:underline" href={`mailto:${commit.email}`}>&lt;{commit.email}&gt;</a></dd>
        <dt className="text-muted-foreground">Date</dt>
        <dd>{date.toLocaleString()} <span className="text-muted-foreground">({relativeTime(commit.committed)})</span></dd>
        <dt className="text-muted-foreground">Commit</dt>
        <dd className="flex min-w-0 items-center gap-1">
          <code className="min-w-0 truncate font-mono" title={commit.id}>{commit.id}</code>
          <Action label="Copy Commit ID" onClick={() => copy(commit.id, "Commit ID")}><CopyIcon /></Action>
        </dd>
        {commit.parents.length > 0 && <>
          <dt className="text-muted-foreground">{commit.parents.length === 1 ? "Parent" : "Parents"}</dt>
          <dd className="flex flex-wrap items-center gap-1"><Parents parents={commit.parents} boundary={commit.boundary} verb="Select" go={select} /></dd>
        </>}
        <OriginRow origin={item.origin} />
        <SessionsRow sessions={sessions} />
        {cards}
      </dl>
      {commit.refs.length > 0 && <div className="flex flex-wrap gap-1">{commit.refs.map(ref => <Badge key={`${ref.kind}:${ref.name}`} reference={ref} color={color} />)}</div>}
      {webUrl && <OpenOnHostButton url={webUrl} />}
      {files}
    </div>
  </section>
}

/** The session that made a commit, as a row of its details. */
export function OriginRow({ origin }: { origin?: OriginTarget }) {
  return origin && <>
    <dt className="text-muted-foreground">Session</dt>
    <dd className="flex min-w-0"><OriginChip origin={origin} labelled /></dd>
  </>
}

/** The sessions at work on a commit's branches, as a row of its details. */
export function SessionsRow({ sessions }: { sessions: readonly BranchSession[] }) {
  return sessions.length > 0 && <>
    <dt className="text-muted-foreground">{ACTIVE_SESSIONS}</dt>
    <dd className="min-w-0"><SessionLines sessions={sessions} /></dd>
  </>
}

type ParentsProps = { parents: string[]; boundary: boolean; verb: string; go: (id: string) => void }

/** A commit's parents as links, or as plain hashes past a shallow clone's edge. */
export function Parents({ parents, boundary, verb, go }: ParentsProps) {
  if (boundary) return <>
    {parents.map(parent => <code key={parent} className="font-mono text-muted-foreground" title={parent}>{parent.slice(0, SHORT_HASH)}</code>)}
    <span className="text-muted-foreground">{NOT_CLONED}</span>
  </>
  return parents.map(parent => <button key={parent} className="rounded font-mono text-primary hover:underline" aria-label={`${verb} parent ${parent.slice(0, SHORT_HASH)}`} title={parent} onClick={() => go(parent)}>{parent.slice(0, SHORT_HASH)}</button>)
}

export function FileStats({ stats }: { stats: RangeFiles["files"][number]["stats"] }) {
  return stats && <span className="shrink-0 text-xs tabular-nums"><span className="text-(--git-added)">+{stats.additions}</span> <span className="text-destructive">−{stats.deletions}</span></span>
}

/** The changeset's files, and a button that opens them: the commit's own
 * tab with `view`, else the first file's change. */
function Files({ detail, commands, view }: { detail: RangeFiles; commands: FileCommands; view?: () => void }) {
  const [tree, setTree] = useFileView(GRAPH_VIEW)
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set())
  const stats = new Map(detail.files.map(file => [file.path, file.stats]))
  const first = detail.files[0]
  return <div>
    <div className="flex items-center gap-1 text-xs">
      <ChangedCounts detail={detail} />
      <span className="flex-1" />
      <FileViewAction tree={tree} setTree={setTree} />
    </div>
    <div role="list" aria-label="Changed files" className="-mx-3 my-1">
      {changeRows(detail.files, tree, closed).map(row => row.kind === "file"
        ? <CommitFileMenu key={row.path} file={row} commands={commands}>
          <div role="listitem" tabIndex={0} title={changeTitle(row)} aria-label={`${row.path}, ${row.status}`} onClick={event => commands.openChanges(row, openIntent(event, false))} onDoubleClick={event => commands.openChanges(row, openIntent(event, true))}
            onAuxClick={onMiddleClick(intent => commands.openChanges(row, intent))} onKeyDown={event => { if (event.key === "Enter") commands.openChanges(row, openIntent(event, true)) }}
            className="group/row flex h-[22px] w-full min-w-0 cursor-default items-center gap-1 pr-3 text-left outline-none hover:bg-accent focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring">
            <Indent depth={row.depth} start={FILE_START} gap={FILE_GAP} />
            {tree && <ChevronSpace />}
            <FileTypeIcon path={row.path} />
            <FileName row={row} />
            <span className="flex-1" />
            <OpenFileAction path={row.path} commands={commands} />
            <FileStats stats={stats.get(row.path) ?? null} />
            <StatusLetter status={row.status} />
          </div>
        </CommitFileMenu>
        : <button key={row.path} role="listitem" aria-expanded={row.open} title={row.path} onClick={() => setClosed(previous => toggled(previous, row.path))}
          className="flex h-[22px] w-full min-w-0 cursor-default items-center gap-1 pr-3 text-left hover:bg-accent">
          <Indent depth={row.depth} start={FILE_START} gap={FILE_GAP} />
          <Chevron open={row.open} /><FileTypeIcon path={row.path} folder open={row.open} /><span className="truncate">{row.name}</span>
        </button>)}
    </div>
    {detail.files.length === 0 && <p className="text-xs text-muted-foreground">No files changed.</p>}
    {detail.truncated && <p role="note" className="text-xs text-muted-foreground">{shownNote(detail)}</p>}
    {view ? <Button variant="secondary" size="sm" className="mt-1 w-full rounded-sm" onClick={view}>View Commit</Button>
      : first && <Button variant="secondary" size="sm" className="mt-1 w-full rounded-sm" onClick={() => commands.openChanges(first, { keep: true })}>Open All Changes</Button>}
  </div>
}
