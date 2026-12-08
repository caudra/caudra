import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import { PersonLabel } from "../parts"
import type { Capabilities, ChangeRequestDetail, RequestRef, Thread } from "@/integrations/schema"
import { AddToSession, requestSource, threadText } from "./add-to-session"
import { CommentBox } from "./review"
import type { WriteAction } from "./use-write"
import { CommentContent } from "./editing"

export function ReviewThread({ thread, request, detail, capabilities, write }: { thread: Thread; request: RequestRef; detail: ChangeRequestDetail; capabilities: Capabilities | undefined; write: WriteAction }) {
  const client = useApp(state => state.integrationsClient)
  const canReply = capabilities?.review && detail.permissions.comment && thread.can_reply
  const canResolve = capabilities?.resolve_threads && detail.permissions.resolve && thread.can_resolve
  return <details open={!thread.outdated} className="rounded border p-3" data-thread-id={thread.id}>
    <summary className="cursor-pointer text-sm pointer-coarse:min-h-11">
      {thread.path}:{thread.start_line ? `${thread.start_line}-` : ""}{thread.line ?? "unknown"} ({thread.side} side)
      {thread.resolved ? " · Resolved" : " · Unresolved"}{thread.outdated && " · Outdated"}
    </summary>
    <div className="mt-3 space-y-3">
      {thread.comments.map(comment => <article key={comment.id} className="space-y-2">
        <PersonLabel person={comment.author} /><CommentContent comment={comment} />
      </article>)}
      <div className="flex flex-wrap gap-2">
        <AddToSession source={requestSource(request, `thread:${thread.id}`)} name={`Review ${thread.path}:${thread.line ?? "unknown"}`} text={threadText(thread, detail.url)} />
        {canResolve && <Button variant="outline" disabled={write.busy} onClick={() => { void write.run(() => client.resolve(request, thread.id, !thread.resolved)) }}>{thread.resolved ? "Unresolve thread" : "Resolve thread"}</Button>}
      </div>
      {canReply && <CommentBox label="Reply to thread" action="Reply" busy={write.busy} submit={body => write.run(() => client.reply(request, thread.id, body))} />}
    </div>
  </details>
}
