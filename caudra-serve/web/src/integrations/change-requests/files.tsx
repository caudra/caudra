import { lazy, Suspense, useCallback, useState } from "react"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"
import { IntegrationFailure } from "../parts"
import type { Capabilities, ChangedFile, ChangeRequestDetail, RequestRef, Thread } from "../schema"
import { useIntegrationRead } from "../use-read"
import { DraftCommentForm } from "./review"
import { ReviewThread } from "./threads"
import type { WriteAction } from "./use-write"

const DiffView = lazy(() => import("@/diff/view"))
export const BINARY_DIFF = "Binary file changed. A text diff is not available."
export const LARGE_DIFF = "This file is too large to show a text diff."
const MAX_DIFF_CHARACTERS = 1_048_576

type FilesProps = { tabId: string; request: RequestRef; detail: ChangeRequestDetail; capabilities: Capabilities | undefined; threads: Thread[]; write: WriteAction; shown: boolean }

function FileContents({ file, ...props }: FilesProps & { file: ChangedFile }) {
  const { request: { host, repo, number }, tabId, detail, capabilities, write } = props
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => client.file({ host, repo, number }, file.path), [client, host, repo, number, file.path])
  const { data, error, refresh } = useIntegrationRead(load, props.shown && !file.binary)
  const binary = file.binary || data?.binary
  const tooLarge = data?.too_large || (data?.old?.length ?? 0) > MAX_DIFF_CHARACTERS || (data?.new?.length ?? 0) > MAX_DIFF_CHARACTERS
  return <>
    {error !== null && <div className="p-3"><IntegrationFailure error={error} /><Button variant="outline" onClick={refresh}>Retry</Button></div>}
    {binary ? <p className="p-3">{BINARY_DIFF}</p> : tooLarge ? <p className="p-3">{LARGE_DIFF}</p> : data ?
      <Suspense fallback={<p className="p-3">Loading diff…</p>}><DiffView path={file.path} old={data.old ?? ""} next={data.new ?? ""} fit split /></Suspense>
      : error === null && <p role="status" className="p-3">Loading diff…</p>}
    <div className="space-y-3 p-3">{props.threads.filter(thread => thread.path === file.path || thread.path === file.previous_path).map(thread => <ReviewThread key={thread.id} thread={thread} request={props.request} detail={detail} capabilities={capabilities} write={write} />)}</div>
    {!binary && capabilities?.review && detail.permissions.review && detail.state === "open" && <DraftCommentForm tabId={tabId} path={file.path} busy={write.busy} />}
  </>
}

function FileRow(props: FilesProps & { file: ChangedFile }) {
  const [expanded, setExpanded] = useState(false)
  const { file } = props
  return <section className="overflow-hidden rounded border">
    <Button variant="ghost" aria-expanded={expanded} className="h-auto w-full flex-wrap justify-start gap-2 whitespace-normal rounded-none py-3 text-left" onClick={() => setExpanded(value => !value)}>
      <span className="break-all font-mono">{file.previous_path && <>{file.previous_path} → </>}{file.path}</span>
      <span>{file.status}</span><span className="text-(--git-added)">+{file.additions}</span><span className="text-destructive">−{file.deletions}</span>
    </Button>
    {expanded && <FileContents {...props} />}
  </section>
}

export function Files(props: FilesProps) {
  const { request: { host, repo, number }, detail } = props
  const client = useApp(state => state.integrationsClient)
  const load = useCallback(() => client.files({ host, repo, number }), [client, host, repo, number, detail.head_sha])
  const { data, error } = useIntegrationRead(load, props.shown, true)
  return <div className="space-y-3">
    {error !== null && <IntegrationFailure error={error} />}
    {!data && !error && <p role="status">Loading files…</p>}
    {data?.items.map(file => <FileRow key={`${detail.head_sha}:${file.path}`} {...props} file={file} />)}
    {data?.truncated && <p className="text-sm text-muted-foreground">The file list is truncated.</p>}
  </div>
}
