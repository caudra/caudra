import { useContext, useId, useRef, useState, type FormEvent } from "react"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Textarea } from "@/components/ui/textarea"
import { randomId } from "@/lib/random-id"
import { undoToast } from "@/lib/toast"
import { StoreContext, useApp } from "@/store"
import type { RequestRef } from "../schema"
import { EMPTY_REVIEW, reviewInput, type DraftComment, type ReviewDraft } from "./drafts"
import type { WriteAction } from "./use-write"

export const DRAFT_DISCARDED = "Draft comment discarded."
export const REVIEW_DRAFT_NOTE = "Review drafts stay in this browser tab until submitted or discarded. Reloading the page removes them."
export const INVALID_COMMENT_LINES = "Use positive whole line numbers. The start line must not be after the end line."

export function CommentBox({ label, action, busy, submit }: { label: string; action: string; busy: boolean; submit: (body: string) => Promise<boolean> }) {
  const id = useId()
  const [body, setBody] = useState("")
  const send = async (event: FormEvent) => {
    event.preventDefault()
    if (!busy && body.trim() && await submit(body)) setBody("")
  }
  return <form className="space-y-2" onSubmit={event => { void send(event) }}>
    <label htmlFor={id}>{label}</label>
    <Textarea id={id} value={body} onChange={event => setBody(event.target.value)} disabled={busy} required />
    <Button type="submit" disabled={busy || !body.trim()}>{action}</Button>
  </form>
}

export function DraftCommentForm({ tabId, path, busy }: { tabId: string; path: string; busy: boolean }) {
  const id = useId()
  const [error, setError] = useState<string | null>(null)
  const draft = useApp(state => state.reviewDrafts[tabId]) ?? EMPTY_REVIEW
  const setDraft = useApp(state => state.setReviewDraft)
  const add = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (busy) return
    const form = event.currentTarget
    const fields = new FormData(form)
    const body = String(fields.get("body") ?? "")
    const line = Number(fields.get("line"))
    const start = String(fields.get("start_line") ?? "")
    const start_line = start ? Number(start) : null
    if (!body.trim()) return
    if (!Number.isInteger(line) || line < 1 || (start_line !== null && (!Number.isInteger(start_line) || start_line < 1 || start_line > line))) {
      setError(INVALID_COMMENT_LINES)
      return
    }
    setError(null)
    const comment: DraftComment = { id: randomId(), path, line, start_line, side: fields.get("side") === "old" ? "old" : "new", body }
    setDraft(tabId, { ...draft, comments: [...draft.comments, comment] })
    form.reset()
  }
  return <form className="space-y-2 border-t p-3" onSubmit={add}>
    <h4 className="font-medium">Draft a line comment</h4>
    <fieldset disabled={busy} className="flex flex-wrap items-end gap-3">
      <div className="space-y-1"><label htmlFor={`${id}-side`}>Side</label><select id={`${id}-side`} name="side" className="block min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11"><option value="new">New</option><option value="old">Old</option></select></div>
      <label htmlFor={`${id}-line`}>Line<Input id={`${id}-line`} name="line" type="number" min={1} step={1} required className="w-24" /></label>
      <label htmlFor={`${id}-start`}>Start line, optional<Input id={`${id}-start`} name="start_line" type="number" min={1} step={1} className="w-24" /></label>
    </fieldset>
    <label htmlFor={`${id}-body`}>Comment</label><Textarea id={`${id}-body`} name="body" disabled={busy} required />
    {error && <p role="alert" className="text-destructive">{error}</p>}
    <Button type="submit" disabled={busy}>Add draft comment</Button>
  </form>
}

export function ReviewForm({ tabId, request, write }: { tabId: string; request: RequestRef; write: WriteAction }) {
  const store = useContext(StoreContext)!
  const busy = useRef(write.busy)
  busy.current = write.busy
  const client = useApp(state => state.integrationsClient)
  const draft = useApp(state => state.reviewDrafts[tabId]) ?? EMPTY_REVIEW
  const setDraft = useApp(state => state.setReviewDraft)
  const id = useId()
  const discard = (comment: DraftComment) => {
    const next = { ...draft, comments: draft.comments.filter(item => item.id !== comment.id) }
    setDraft(tabId, next)
    undoToast(DRAFT_DISCARDED, () => {
      if (!busy.current && store.getState().reviewDrafts[tabId] === next) setDraft(tabId, draft)
    })
  }
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (draft.verdict === "comment" && !draft.body.trim() && draft.comments.length === 0) return
    if (await write.run(() => client.review(request, reviewInput(draft))) && store.getState().reviewDrafts[tabId] === draft) setDraft(tabId, null)
  }
  return <form className="space-y-3 rounded border p-3" onSubmit={event => { void submit(event) }}>
    <h3 className="font-medium">Submit review</h3>
    <p className="text-xs text-muted-foreground">{REVIEW_DRAFT_NOTE}</p>
    <ul className="space-y-2">{draft.comments.map(comment => <li key={comment.id} className="rounded border p-2">
      <p className="font-mono text-xs">{comment.path}:{comment.start_line ? `${comment.start_line}–` : ""}{comment.line} ({comment.side})</p>
      <p className="whitespace-pre-wrap">{comment.body}</p>
      <Button type="button" variant="ghost" disabled={write.busy} onClick={() => discard(comment)}>Discard draft</Button>
    </li>)}</ul>
    <label htmlFor={`${id}-verdict`}>Verdict</label>
    <select id={`${id}-verdict`} value={draft.verdict} disabled={write.busy} onChange={event => setDraft(tabId, { ...draft, verdict: event.target.value as ReviewDraft["verdict"] })} className="block min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
      <option value="comment">Comment</option><option value="approve">Approve</option><option value="request_changes">Request changes</option>
    </select>
    <label htmlFor={`${id}-body`}>Review summary</label><Textarea id={`${id}-body`} value={draft.body} disabled={write.busy} onChange={event => setDraft(tabId, { ...draft, body: event.target.value })} />
    <Button type="submit" disabled={write.busy || (draft.verdict === "comment" && !draft.body.trim() && draft.comments.length === 0)}>Submit review</Button>
  </form>
}
