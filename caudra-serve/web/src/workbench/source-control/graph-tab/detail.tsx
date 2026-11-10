import { useEffect, useRef, useState } from "react"
import { cn } from "cn"
import { CopyIcon, ListIcon, ListTreeIcon, XIcon } from "lucide-react"

import { FileTypeIcon } from "@/components/file-icon"
import { Button } from "@/components/ui/button"
import type { workbenchClient } from "../../client"
import { errorMessage, SHORT_HASH } from "../../model"
import type { CommitDetail } from "../../schema"
import { changeRows } from "../model"
import { Action, Chevron, StatusLetter } from "../parts"
import { copy } from "../graph/actions"
import { relativeTime } from "../graph/format"
import { paint } from "../graph/lanes"
import { Badge, sum } from "../graph/row"
import type { GraphItem } from "../graph/use-graph"

const URL_PATTERN = /(https?:\/\/[^\s<>()]+)/
const INDENT = 8
const VIEW_KEY = "caudra-graph-files-view"

type Detail = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; detail: CommitDetail }

/** The commit `id`'s files and message, read once and kept while the tab is open. */
export function useCommitDetail(client: ReturnType<typeof workbenchClient>, id: string | null): Detail | null {
  const cache = useRef(new Map<string, CommitDetail>())
  const [state, setState] = useState<{ id: string; detail: Detail } | null>(null)
  useEffect(() => {
    if (id === null || cache.current.has(id)) return
    let live = true
    setState({ id, detail: { kind: "loading" } })
    client.commitDetail(id).then(detail => {
      cache.current.set(id, detail)
      if (live) setState({ id, detail: { kind: "ready", detail } })
    }, error => { if (live) setState({ id, detail: { kind: "error", error: errorMessage(error) } }) })
    return () => { live = false }
  }, [client, id])
  if (id === null) return null
  const cached = cache.current.get(id)
  if (cached) return { kind: "ready", detail: cached }
  return state?.id === id ? state.detail : { kind: "loading" }
}

/** `text` with its web addresses as links. */
function Linked({ text }: { text: string }) {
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
  open: (path: string, pin: boolean) => void
}

/** The selected commit: its message, author, date, hash, parents, refs and files. */
export function DetailPane({ item, detail, upstream, close, select, open }: DetailPaneProps) {
  if (!item) return <p className="wb-empty">Select a commit to see its details.</p>
  const { commit, row } = item
  const header = (title: string) => <div className="flex h-8 shrink-0 items-center gap-1 border-b pr-1 pl-3">
    <span className="min-w-0 flex-1 truncate text-xs font-semibold">{title}</span>
    <Action label="Close Details" onClick={close}><XIcon /></Action>
  </div>
  if (!commit) {
    const incoming = row.kind === "incoming"
    return <section aria-label="Commit details" className="flex min-h-0 flex-1 flex-col">
      {header(incoming ? "Incoming Changes" : "Outgoing Changes")}
      <p className="wb-empty">{incoming
        ? `Commits on ${upstream ?? "the upstream branch"} that this branch does not have yet. Pull to bring them in.`
        : "Commits on this branch that its upstream does not have yet. Push to share them."}</p>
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
          <dd className="flex flex-wrap gap-1">{commit.parents.map(parent => <button key={parent} className="rounded font-mono text-primary hover:underline" aria-label={`Select parent ${parent.slice(0, SHORT_HASH)}`} onClick={() => select(parent)}>{parent.slice(0, SHORT_HASH)}</button>)}</dd>
        </>}
      </dl>
      {commit.refs.length > 0 && <div className="flex flex-wrap gap-1">{commit.refs.map(ref => <Badge key={`${ref.kind}:${ref.name}`} reference={ref} color={color} />)}</div>}
      {detail?.kind === "error" ? <p role="alert" className="text-xs text-destructive">{detail.error}</p>
        : detail?.kind === "ready" ? <Files detail={detail.detail} open={open} />
        : <p role="status" className="text-xs text-muted-foreground">Loading files…</p>}
    </div>
  </section>
}

function FileStats({ stats }: { stats: CommitDetail["files"][number]["stats"] }) {
  return stats && <span className="shrink-0 text-xs tabular-nums"><span className="text-(--git-added)">+{stats.additions}</span> <span className="text-destructive">−{stats.deletions}</span></span>
}

function Files({ detail, open }: { detail: CommitDetail; open: (path: string, pin: boolean) => void }) {
  const [tree, setTreeState] = useState(() => localStorage.getItem(VIEW_KEY) === "tree")
  const [closed, setClosed] = useState<ReadonlySet<string>>(new Set())
  const setTree = (next: boolean) => { localStorage.setItem(VIEW_KEY, next ? "tree" : "list"); setTreeState(next) }
  const stats = new Map(detail.files.map(file => [file.path, file.stats]))
  const count = detail.files.length
  const first = detail.files[0]
  return <div>
    <div className="flex items-center gap-1 text-xs">
      <span className="font-semibold">{count} {count === 1 ? "file" : "files"} changed</span>
      <span className="text-(--git-added)">+{sum(detail, "additions")}</span>
      <span className="text-destructive">−{sum(detail, "deletions")}</span>
      <span className="flex-1" />
      <Action label={tree ? "View as List" : "View as Tree"} onClick={() => setTree(!tree)}>{tree ? <ListIcon /> : <ListTreeIcon />}</Action>
    </div>
    <div role="list" aria-label="Changed files" className="-mx-3 my-1">
      {changeRows(detail.files, tree, closed).map(row => row.kind === "file"
        ? <button key={row.path} role="listitem" title={row.path} aria-label={`${row.path}, ${row.status}`} onClick={() => open(row.path, false)} onDoubleClick={() => open(row.path, true)}
          className="flex h-[22px] w-full min-w-0 cursor-default items-center gap-1.5 pr-3 text-left hover:bg-accent focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring" style={{ paddingLeft: 12 + row.depth * INDENT }}>
          <FileTypeIcon path={row.path} />
          <span className={cn("shrink-0 truncate", row.status === "D" && "line-through")}>{row.name}</span>
          {row.directory && !tree && <span className="min-w-0 truncate text-xs text-muted-foreground">{row.directory}</span>}
          <span className="flex-1" />
          <FileStats stats={stats.get(row.path) ?? null} />
          <StatusLetter status={row.status} />
        </button>
        : <button key={row.path} role="listitem" aria-expanded={row.open} title={row.path} onClick={() => setClosed(previous => { const next = new Set(previous); if (!next.delete(row.path)) next.add(row.path); return next })}
          className="flex h-[22px] w-full min-w-0 cursor-default items-center gap-1 pr-3 text-left hover:bg-accent" style={{ paddingLeft: 12 + row.depth * INDENT }}>
          <Chevron open={row.open} /><FileTypeIcon path={row.path} folder open={row.open} /><span className="truncate">{row.name}</span>
        </button>)}
    </div>
    {count === 0 && <p className="text-xs text-muted-foreground">No files changed.</p>}
    {detail.truncated && <p className="text-xs text-muted-foreground">More files changed than shown.</p>}
    {first && <Button variant="secondary" size="sm" className="mt-1 w-full rounded-sm" onClick={() => open(first.path, true)}>Open All Changes</Button>}
  </div>
}
