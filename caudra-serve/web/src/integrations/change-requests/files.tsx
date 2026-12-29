import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react"
import { InfoIcon } from "lucide-react"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { useApp } from "@/store"
import { lineCount, type Side } from "#web/diff/model"
import type { LineWidget } from "#web/diff/view"
import { IntegrationFailure } from "../parts"
import type { Capabilities, ChangedFile, ChangeRequestDetail, RequestRef, Thread, ViewedFile, ViewedState } from "@/integrations/schema"
import { useIntegrationRead } from "../use-read"
import { DraftCommentForm, PendingComment } from "./review"
import { EMPTY_REVIEW } from "@/integrations/change-requests/drafts"
import { ReviewThread } from "./threads"
import type { WriteAction } from "./use-write"
import { useViewed } from "./use-viewed"
import { integrationBinarySource } from "./binary-source"
import type { BinarySource } from "#web/binary/source"
import { visualKindOf } from "#web/diff/visual/kind"

const DiffView = lazy(() => import("#web/diff/view"))
const BinaryDiff = lazy(() => import("#web/binary/diff").then(module => ({ default: module.BinaryDiff })))
const BinaryHex = lazy(() => import("#web/binary/hex").then(module => ({ default: module.BinaryHex })))
const VisualDiff = lazy(() => import("#web/diff/visual/visual-diff").then(module => ({ default: module.VisualDiff })))
const TextVisualDiff = lazy(() => import("#web/diff/visual/visual-diff").then(module => ({ default: module.TextVisualDiff })))
export const BINARY_DIFF = "Binary file changed. A text diff is not available."
export const LARGE_DIFF = "This file is too large to show a text diff."
const MAX_DIFF_CHARACTERS = 1_048_576
const NO_VIEWED: ViewedFile[] = []
export const VIEWED_CHANGED = "This file changed since you marked it as viewed."

const hexView = (source: BinarySource) => <BinaryHex source={source} />

type FilesProps = { tabId: string; request: RequestRef; detail: ChangeRequestDetail; capabilities: Capabilities | undefined; threads: Thread[]; write: WriteAction; shown: boolean; service?: string }

function FileContents({ file, ...props }: FilesProps & { file: ChangedFile }) {
  const { request: { host, repo, number }, tabId, detail, capabilities, write } = props
  const client = useApp(state => state.integrationsClient)
  const draft = useApp(state => state.reviewDrafts[tabId]) ?? EMPTY_REVIEW
  const [selection, setSelection] = useState<{ side: Side; anchor: number; line: number; start_line: number | null } | null>(null)
  const load = useCallback(() => client.file({ host, repo, number }, file.path), [client, host, repo, number, file.path])
  const { data, error, refresh } = useIntegrationRead(load, props.shown)
  const binary = file.binary || data?.binary
  const source = useMemo(() => integrationBinarySource({ host, repo, number }, file, data), [host, repo, number, file, data, detail.head_sha])
  const tooLarge = data?.too_large || (data?.old?.length ?? 0) > MAX_DIFF_CHARACTERS || (data?.new?.length ?? 0) > MAX_DIFF_CHARACTERS
  const present = (side: Side, line: number | null) => !!data && !binary && !tooLarge && line !== null && Number.isInteger(line) && line >= 1 && line <= lineCount((side === "old" ? data.old : data.new) ?? "")
  const threads = props.threads.filter(thread => thread.path === file.path || thread.path === file.previous_path)
  const inline = threads.filter(thread => !thread.outdated && present(thread.side, thread.line))
  const renderThread = (thread: Thread) => <ReviewThread key={thread.id} thread={thread} request={props.request} detail={detail} capabilities={capabilities} write={write} />
  const widgets: LineWidget[] = inline.map(thread => ({ key: thread.id, side: thread.side, line: thread.line!, render: () => renderThread(thread) }))
  for (const comment of draft.comments) if (comment.path === file.path && present(comment.side, comment.line)) widgets.push({ key: `pending:${comment.id}`, side: comment.side, line: comment.line, render: () => <PendingComment comment={comment} /> })
  const canReview = capabilities?.review && detail.permissions.review && detail.state === "open"
  if (selection && canReview && present(selection.side, selection.line)) widgets.push({ key: "draft-editor", side: selection.side, line: selection.line, render: () => <DraftCommentForm tabId={tabId} path={file.path} {...selection} commentRanges={capabilities?.comment_ranges ?? true} busy={write.busy} close={() => setSelection(null)} /> })
  const selectLine = (side: Side, line: number, extend: boolean) => {
    if (write.busy) return
    setSelection(previous => {
      const anchor = capabilities?.comment_ranges !== false && extend && previous?.side === side ? previous.anchor : line
      return { side, anchor, line: Math.max(anchor, line), start_line: anchor === line ? null : Math.min(anchor, line) }
    })
  }
  const kind = visualKindOf(file.path)
  const text = data && <Suspense fallback={<p className="p-3">Loading diff…</p>}><DiffView path={file.path} old={data.old ?? ""} next={data.new ?? ""} fit split lineWidgets={widgets} onLineAction={canReview ? selectLine : undefined} /></Suspense>
  return <>
    {error !== null && <div className="p-3"><IntegrationFailure error={error} onRetry={refresh} /></div>}
    {binary ? !data ? error === null ? <p role="status" className="p-3">Loading diff…</p> : <p className="p-3">{BINARY_DIFF}</p>
      : <Suspense fallback={<p className="p-3">{BINARY_DIFF}</p>}>{kind ? <VisualDiff kind={kind} source={source} hex={hexView} summary />
        : <BinaryDiff source={source} hex={hexView} />}</Suspense>
      : tooLarge ? <p className="p-3">{LARGE_DIFF}</p> : data ? kind
        ? <Suspense fallback={<p className="p-3">Loading diff…</p>}><TextVisualDiff kind={kind} path={file.path} old={data.old} next={data.new} text={text} hex={hexView} /></Suspense>
        : text
      : error === null && <p role="status" className="p-3">Loading diff…</p>}
    <div className="space-y-3 p-3">{threads.filter(thread => !inline.includes(thread)).map(renderThread)}</div>
  </>
}

function FileRow(props: FilesProps & { file: ChangedFile; viewed?: ViewedState; toggleViewed: (shift: boolean) => void }) {
  const [expanded, setExpanded] = useState(false)
  const { file } = props
  const section = useRef<HTMLElement>(null)
  const wasExpanded = useRef(false)
  useEffect(() => { if (props.viewed === "viewed") setExpanded(false) }, [props.viewed])
  useLayoutEffect(() => {
    if (wasExpanded.current && !expanded) section.current?.scrollIntoView({ block: "nearest" })
    wasExpanded.current = expanded
  }, [expanded])
  return <section ref={section} className="overflow-clip rounded border">
    <Sticky off={!expanded} className="flex items-center gap-2 pr-3 [--sticky-inset:-1rem]"><Button variant="ghost" aria-expanded={expanded} className="h-auto min-w-0 flex-1 flex-wrap justify-start gap-2 whitespace-normal rounded-none py-3 text-left" onClick={() => setExpanded(value => !value)}>
      <span className="break-all font-mono">{file.previous_path && <>{file.previous_path} → </>}{file.path}</span>
      <span>{file.status}</span><span className="text-(--git-added)">+{file.additions}</span><span className="text-destructive">−{file.deletions}</span>
    </Button>
    {props.viewed !== undefined && <Tooltip><TooltipTrigger asChild><label className="flex shrink-0 cursor-pointer items-center gap-2 pointer-coarse:min-h-11">
      <input type="checkbox" aria-label={`Viewed ${file.path}`} checked={props.viewed === "viewed"} onChange={() => {}} onClick={event => props.toggleViewed(event.shiftKey)} />{props.viewed === "dismissed" ? "Changed" : "Viewed"}
    </label></TooltipTrigger><TooltipContent>{props.viewed === "dismissed" ? VIEWED_CHANGED : `Mark ${file.path} as viewed`}</TooltipContent></Tooltip>}
    </Sticky>
    {expanded && <div className="isolate"><FileContents {...props} /></div>}
  </section>
}

export function Files(props: FilesProps) {
  const { request: { host, repo, number }, detail } = props
  const client = useApp(state => state.integrationsClient)
  const viewedMode = props.capabilities?.viewed_files ?? "none"
  const load = useCallback(async () => {
    const [files, viewed] = await Promise.all([client.files({ host, repo, number }), viewedMode === "none" ? Promise.resolve({ items: NO_VIEWED }) : client.viewed({ host, repo, number })])
    return { ...files, viewed: viewed.items }
  }, [client, host, repo, number, detail.head_sha, viewedMode])
  const { data, error } = useIntegrationRead(load, props.shown, true)
  const viewed = useViewed(props.request, data?.viewed ?? NO_VIEWED)
  const paths = data?.items.map(file => file.path) ?? []
  return <div className="space-y-3">
    {error !== null && <IntegrationFailure error={error} />}
    {!data && !error && <p role="status">Loading files…</p>}
    {data && viewedMode !== "none" && <div className="flex items-center gap-2 text-muted-foreground"><span>{paths.filter(path => viewed.state(path) === "viewed").length} / {paths.length} viewed</span>{viewedMode === "server" && <Tooltip><TooltipTrigger asChild><button aria-label="About viewed files" className="pointer-coarse:min-h-11 pointer-coarse:min-w-11"><InfoIcon className="size-4" /></button></TooltipTrigger><TooltipContent>Caudra keeps these marks. {props.service ?? "The service"} does not show them.</TooltipContent></Tooltip>}</div>}
    {data?.items.map(file => <FileRow key={`${detail.head_sha}:${file.path}`} {...props} file={file} viewed={viewedMode === "none" ? undefined : viewed.state(file.path)} toggleViewed={shift => viewed.toggle(paths, file.path, shift)} />)}
    {data?.truncated && <p className="text-sm text-muted-foreground">The file list is truncated.</p>}
  </div>
}
