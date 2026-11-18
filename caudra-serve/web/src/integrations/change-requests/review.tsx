import { useContext, useId, useRef, useState, type FormEvent } from "react"
import { Button } from "#web/components/ui/button"
import { MarkdownTextarea } from "../markdown-textarea"
import { IntegrationMarkdown } from "../parts"
import { randomId } from "@/lib/random-id"
import { undoToast } from "#web/lib/toast"
import { StoreContext, useApp } from "@/store"
import type { ChangeRequestDetail, RequestRef } from "@/integrations/schema"
import { EMPTY_REVIEW, reviewInput, type DraftComment, type ReviewDraft } from "@/integrations/change-requests/drafts"
import type { WriteAction } from "./use-write"

export const DRAFT_DISCARDED = "Draft comment discarded."
export const REVIEW_DRAFT_NOTE = "Review drafts stay in this browser tab until submitted or discarded. Reloading the page removes them."
const VERDICTS: ReviewDraft["verdict"][] = ["comment", "approve", "request_changes"]
const VERDICT_LABELS = { comment: "Comment", approve: "Approve", request_changes: "Request changes" }

export function CommentBox({ label, action, busy, submit }: { label: string; action: string; busy: boolean; submit: (body: string) => Promise<boolean> }) {
  const id = useId()
  const [body, setBody] = useState("")
  const send = async (event: FormEvent) => {
    event.preventDefault()
    if (!busy && body.trim() && await submit(body)) setBody("")
  }
  return <form className="space-y-2" onSubmit={event => { void send(event) }}>
    <label htmlFor={id}>{label}</label>
    <MarkdownTextarea id={id} value={body} onValueChange={setBody} disabled={busy} required />
    <Button type="submit" disabled={busy || !body.trim()}>{action}</Button>
  </form>
}

export function DraftCommentForm({ tabId, path, side, line, start_line, commentRanges, busy, close }: { tabId: string; path: string; side: DraftComment["side"]; line: number; start_line: number | null; commentRanges: boolean; busy: boolean; close: () => void }) {
  const id = useId()
  const [body, setBody] = useState("")
  const draft = useApp(state => state.reviewDrafts[tabId]) ?? EMPTY_REVIEW
  const setDraft = useApp(state => state.setReviewDraft)
  const add = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (busy) return
    if (!body.trim()) return
    const comment: DraftComment = { id: randomId(), path, line, start_line, side, body }
    setDraft(tabId, { ...draft, comments: [...draft.comments, comment] })
    close()
  }
  return <form className="space-y-2 rounded border p-3" onSubmit={add}>
    <h4 className="font-medium">Draft a line comment</h4>
    <p className="font-mono text-xs">{path}:{start_line ? `${start_line}-` : ""}{line} ({side} side)</p>
    {commentRanges && <p className="text-xs text-muted-foreground">Shift-click another line on this side to select a range.</p>}
    <label htmlFor={`${id}-body`}>Comment</label><MarkdownTextarea id={`${id}-body`} value={body} onValueChange={setBody} disabled={busy} required />
    <div className="flex gap-2"><Button type="submit" disabled={busy || !body.trim()}>Add draft comment</Button><Button type="button" variant="ghost" disabled={busy} onClick={close}>Cancel</Button></div>
  </form>
}

export function PendingComment({ comment }: { comment: DraftComment }) {
  return <article className="space-y-2 rounded border p-3" data-draft-id={comment.id}>
    <p className="text-xs text-muted-foreground">Pending review</p>
    <p className="font-mono text-xs">{comment.path}:{comment.start_line ? `${comment.start_line}-` : ""}{comment.line} ({comment.side} side)</p>
    <IntegrationMarkdown text={comment.body} />
  </article>
}

export function ReviewForm({ tabId, request, write, verdicts }: { tabId: string; request: RequestRef; write: WriteAction; verdicts?: ChangeRequestDetail["verdicts"] }) {
  const store = useContext(StoreContext)!
  const busy = useRef(write.busy)
  busy.current = write.busy
  const client = useApp(state => state.integrationsClient)
  const draft = useApp(state => state.reviewDrafts[tabId]) ?? EMPTY_REVIEW
  const setDraft = useApp(state => state.setReviewDraft)
  const id = useId()
  const allowed = verdicts ?? VERDICTS
  const verdict = allowed.includes(draft.verdict) ? draft.verdict : allowed.includes("comment") ? "comment" : allowed[0]
  const discard = (comment: DraftComment) => {
    const next = { ...draft, comments: draft.comments.filter(item => item.id !== comment.id) }
    setDraft(tabId, next)
    undoToast(DRAFT_DISCARDED, () => {
      if (!busy.current && store.getState().reviewDrafts[tabId] === next) setDraft(tabId, draft)
    })
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (!verdict || (verdict === "comment" && !draft.body.trim() && draft.comments.length === 0)) return
    if (await write.run(() => client.review(request, reviewInput({ ...draft, verdict }))) && store.getState().reviewDrafts[tabId] === draft) setDraft(tabId, null)
  }
  return <form className="space-y-3 rounded border p-3" onSubmit={event => { void submit(event) }}>
    <h3 className="font-medium">Submit review</h3>
    <p className="text-xs text-muted-foreground">{REVIEW_DRAFT_NOTE}</p>
    <ul className="space-y-2">{draft.comments.map(comment => <li key={comment.id} className="rounded border p-2">
      <p className="font-mono text-xs">{comment.path}:{comment.start_line ? `${comment.start_line}–` : ""}{comment.line} ({comment.side})</p>
      <IntegrationMarkdown text={comment.body} />
      <Button type="button" variant="ghost" disabled={write.busy} onClick={() => discard(comment)}>Discard draft</Button>
    </li>)}</ul>
    <label htmlFor={`${id}-verdict`}>Verdict</label>
    <select id={`${id}-verdict`} value={verdict ?? ""} disabled={write.busy || !verdict} onChange={event => { const verdict = allowed.find(verdict => verdict === event.target.value); if (verdict) setDraft(tabId, { ...draft, verdict }) }} className="block min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
      {allowed.map(verdict => <option key={verdict} value={verdict}>{VERDICT_LABELS[verdict]}</option>)}
    </select>
    <label htmlFor={`${id}-body`}>Review summary</label><MarkdownTextarea id={`${id}-body`} value={draft.body} disabled={write.busy} onValueChange={body => setDraft(tabId, { ...draft, body })} />
    <Button type="submit" disabled={write.busy || !verdict || (verdict === "comment" && !draft.body.trim() && draft.comments.length === 0)}>Submit review</Button>
  </form>
}
