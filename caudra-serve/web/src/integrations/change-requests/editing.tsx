import { createContext, useContext, useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { PencilIcon } from "lucide-react"
import { toast } from "sonner"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { useApp } from "@/store"
import { IntegrationMarkdown } from "../parts"
import { IntegrationContentProvider } from "../content"
import { MarkdownTextarea } from "../markdown-textarea"
import type { Capabilities, ChangeRequestDetail, Comment, RequestRef } from "@/integrations/schema"
import { Reactions } from "./reactions"
import { toggleTask } from "./extras-model"
import { useInlineConfirm } from "./use-inline-confirm"

export const COMMENT_SAVE_FAILED = "Could not save the comment"
export const COMMENT_DELETE_FAILED = "Could not delete the comment"
export const TITLE_FAILED = "Could not save the title"
export const DESCRIPTION_FAILED = "Could not save the description"
const Extras = createContext<{ request: RequestRef; detail: ChangeRequestDetail; capabilities?: Capabilities; login?: string; refresh: () => void; editing: string | null; setEditing: (id: string | null) => void } | null>(null)

export function ExtrasProvider({ children, ...props }: Omit<NonNullable<ReturnType<typeof useExtras>>, "editing" | "setEditing"> & { children: ReactNode }) {
  const [editing, setEditing] = useState<string | null>(null)
  return <Extras.Provider value={{ ...props, editing, setEditing }}><IntegrationContentProvider {...props.request} capabilities={props.capabilities} requestUrl={props.detail.url}>{children}</IntegrationContentProvider></Extras.Provider>
}
function useExtras() { return useContext(Extras) }

export function SubjectReactions({ subject, groups }: { subject: string | null; groups: Comment["reactions"] }) {
  const extras = useExtras()
  return extras?.capabilities?.reactions && <Reactions request={extras.request} subject={subject} groups={groups} allowed={extras.detail.permissions.comment} login={extras.login} refresh={extras.refresh} />
}

export function editorKey(event: KeyboardEvent, save: () => void, cancel: () => void, multiline = true) {
  if (event.nativeEvent.isComposing || event.repeat) return
  if (event.key === "Escape") { event.preventDefault(); cancel() }
  if (event.key === "Enter" && (!multiline || event.ctrlKey || event.metaKey)) { event.preventDefault(); save() }
}

export function CommentContent({ comment }: { comment: Comment }) {
  const extras = useExtras()
  const client = useApp(state => state.integrationsClient)
  const [draft, setDraft] = useState(comment.body)
  const [body, setBody] = useState<{ server: string; value: string } | null>(null)
  const [deleted, setDeleted] = useState(false)
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const editing = extras?.editing === comment.id && comment.can_edit && extras.capabilities?.edit_comments
  const cancel = () => extras?.setEditing(null)
  const save = async (remove: boolean) => {
    if (!extras || pending.current || !comment.can_edit || !(remove ? extras.capabilities?.delete_comments : extras.capabilities?.edit_comments) || (!remove && !draft.trim())) return
    pending.current = true
    setBusy(true)
    try {
      if (remove) { await client.deleteComment(extras.request, comment.id); setDeleted(true) }
      else { const saved = await client.editComment(extras.request, comment.id, draft); setBody({ server: comment.body, value: saved.body }); cancel() }
      extras.refresh()
    } catch { toast.error(remove ? COMMENT_DELETE_FAILED : COMMENT_SAVE_FAILED) }
    finally { pending.current = false; setBusy(false) }
  }
  const { armed, ...confirm } = useInlineConfirm(() => { void save(true) })
  if (deleted) return null
  return <>
    {editing ? <div className="space-y-2">
      <MarkdownTextarea autoFocus aria-label="Edit comment" className="min-h-28 w-full rounded border bg-background p-2" value={draft} onValueChange={setDraft} disabled={busy} onKeyDown={event => editorKey(event, () => { void save(false) }, cancel)} />
      <div className="flex gap-2"><Button className="pointer-coarse:min-h-11" disabled={busy || !draft.trim()} onClick={() => { void save(false) }}>{busy ? "Saving…" : "Save"}</Button><Button className="pointer-coarse:min-h-11" variant="ghost" disabled={busy} onClick={cancel}>Cancel</Button></div>
    </div> : <IntegrationMarkdown text={body?.server === comment.body ? body.value : comment.body} />}
    <div className="flex flex-wrap items-center gap-2">
      <SubjectReactions subject={comment.id} groups={comment.reactions} />
      {comment.can_edit && extras?.capabilities?.edit_comments && !editing && <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => { setDraft(body?.server === comment.body ? body.value : comment.body); extras.setEditing(comment.id) }}>Edit comment</Button>}
      {comment.can_edit && extras?.capabilities?.delete_comments && <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" disabled={busy} {...confirm}>{armed ? "Confirm delete?" : "Delete"}</Button>}
    </div>
  </>
}

export function RequestTitle({ title, number, sigil }: { title: string; number: number; sigil: string }) {
  const extras = useExtras()
  const client = useApp(state => state.integrationsClient)
  const [draft, setDraft] = useState<string | null>(null)
  const [saved, setSaved] = useState<{ server: string; value: string } | null>(null)
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const shown = saved?.server === title ? saved.value : title
  const save = async () => {
    if (!extras || draft === null || pending.current) return
    if (!draft.trim() || draft.trim() === shown) { setDraft(null); return }
    pending.current = true
    setBusy(true)
    try { await client.edit(extras.request, { title: draft.trim(), body: null }); setSaved({ server: title, value: draft.trim() }); setDraft(null); extras.refresh() }
    catch { toast.error(TITLE_FAILED) }
    finally { pending.current = false; setBusy(false) }
  }
  return <div className="flex items-center gap-2">
    {draft !== null ? <Input autoFocus aria-label="Title" className="h-auto rounded border bg-background p-2 text-xl md:text-xl" value={draft} disabled={busy} onChange={event => setDraft(event.target.value)} onKeyDown={event => editorKey(event, () => { void save() }, () => setDraft(null), false)} /> : <h1 className="text-xl font-semibold">{sigil}{number} {shown}</h1>}
    {extras?.capabilities?.edit_change_requests && extras.detail.viewer.can_update && draft === null && <Button variant="ghost" size="icon" aria-label="Edit title" className="pointer-coarse:min-h-11 pointer-coarse:min-w-11" onClick={() => setDraft(shown)}><PencilIcon className="size-4" /></Button>}
  </div>
}

export function Description({ detail }: { detail: ChangeRequestDetail }) {
  const extras = useExtras()
  const client = useApp(state => state.integrationsClient)
  const [draft, setDraft] = useState<string | null>(null)
  const [preview, setPreview] = useState(false)
  const [optimistic, setOptimistic] = useState<{ value: string; read: ChangeRequestDetail | null } | null>(null)
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const latest = useRef(detail)
  latest.current = detail
  useEffect(() => { if (optimistic?.read && optimistic.read !== detail) setOptimistic(null) }, [detail, optimistic])
  const shown = optimistic?.value ?? detail.body
  const allowed = !!extras?.capabilities?.edit_change_requests && detail.viewer.can_update
  const save = async (body: string) => {
    if (!extras || !allowed || pending.current) return
    pending.current = true
    setBusy(true)
    const previous = optimistic
    setOptimistic({ value: body, read: null })
    try {
      await client.edit(extras.request, { title: null, body })
      setOptimistic({ value: body, read: latest.current })
      setDraft(null)
      extras.refresh()
    } catch { setOptimistic(previous); toast.error(DESCRIPTION_FAILED) }
    finally { pending.current = false; setBusy(false) }
  }
  const rendered = (text: string, tasks = false) => text ? <IntegrationMarkdown text={text} onTaskToggle={tasks && allowed && !busy ? offset => { void save(toggleTask(text, offset)) } : undefined} /> : <p className="italic text-muted-foreground">No description provided.</p>
  return <div className="space-y-2">
    {draft === null ? rendered(shown, true) : <div className="space-y-2" onKeyDown={event => { if (preview) editorKey(event, () => { void save(draft) }, () => setDraft(null)) }}>
      <div role="tablist" aria-label="Description editor" className="flex gap-1">{["Write", "Preview"].map(name => <Button key={name} role="tab" aria-selected={preview === (name === "Preview")} variant="ghost" className="pointer-coarse:min-h-11" onClick={() => setPreview(name === "Preview")}>{name}</Button>)}</div>
      {preview ? rendered(draft) : <MarkdownTextarea autoFocus aria-label="Description" placeholder={`Describe this ${extras?.capabilities?.change_request_noun ?? "change request"}`} className="min-h-40 w-full rounded border bg-background p-2" value={draft} disabled={busy} onValueChange={setDraft} onKeyDown={event => editorKey(event, () => { void save(draft) }, () => setDraft(null))} />}
      <div className="flex gap-2"><Button className="pointer-coarse:min-h-11" disabled={busy} onClick={() => { void save(draft) }}>{busy ? "Saving…" : "Save"}</Button><Button className="pointer-coarse:min-h-11" variant="ghost" disabled={busy} onClick={() => setDraft(null)}>Cancel</Button></div>
    </div>}
    {allowed && draft === null && <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => { setDraft(shown); setPreview(false) }}>Edit description</Button>}
    <SubjectReactions subject={null} groups={detail.reactions} />
  </div>
}
