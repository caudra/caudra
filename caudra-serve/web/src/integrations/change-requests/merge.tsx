import { useId, useState } from "react"
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Textarea } from "@/components/ui/textarea"
import { useApp } from "@/store"
import type { Capabilities, ChangeRequestDetail, MergeInput, RequestRef } from "../schema"
import type { WriteAction } from "./use-write"

export const MERGE_WARNING = "This merges the pull request into its base branch. This action cannot be undone here."
export const CLOSE_WARNING = "This closes the pull request without merging it. You can reopen it later."

export function MergeControls({ request, detail, capabilities, write }: { request: RequestRef; detail: ChangeRequestDetail; capabilities: Capabilities; write: WriteAction }) {
  const client = useApp(state => state.integrationsClient)
  const id = useId()
  const [chosen, setChosen] = useState(capabilities.merge_methods[0])
  const [title, setTitle] = useState(detail.title)
  const [message, setMessage] = useState("")
  const [confirmation, setConfirmation] = useState<MergeInput | null>(null)
  const method = chosen && capabilities.merge_methods.includes(chosen) ? chosen : capabilities.merge_methods[0]
  const open = detail.state === "open"
  return <div className="space-y-3">
    {detail.permissions.merge && open && method && <div className="space-y-2 rounded border p-3">
      <label htmlFor={`${id}-method`}>Merge method</label>
      <select id={`${id}-method`} value={method} disabled={write.busy} onChange={event => setChosen(event.target.value as MergeInput["method"])} className="block min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
        {capabilities.merge_methods.map(method => <option key={method} value={method}>{method}</option>)}
      </select>
      {method !== "rebase" && <>
        <label htmlFor={`${id}-title`}>Commit title</label><Input id={`${id}-title`} value={title} disabled={write.busy} onChange={event => setTitle(event.target.value)} />
        <label htmlFor={`${id}-message`}>Commit message</label><Textarea id={`${id}-message`} value={message} disabled={write.busy} onChange={event => setMessage(event.target.value)} />
      </>}
      {detail.draft && <p className="text-sm text-muted-foreground">Mark this pull request ready for review before merging.</p>}
      <Button disabled={write.busy || detail.draft} onClick={() => setConfirmation({ method, title: method === "rebase" ? null : title, message: method === "rebase" ? null : message, expected_head_sha: detail.head_sha })}>Merge pull request</Button>
      <AlertDialog open={confirmation !== null} onOpenChange={open => { if (!open) setConfirmation(null) }}>
        <AlertDialogContent>
          <AlertDialogHeader><AlertDialogTitle>Merge pull request?</AlertDialogTitle><AlertDialogDescription>{MERGE_WARNING}</AlertDialogDescription></AlertDialogHeader>
          <AlertDialogFooter><AlertDialogCancel>Cancel</AlertDialogCancel><AlertDialogAction disabled={write.busy || !confirmation} onClick={() => { if (confirmation) void write.run(() => client.merge(request, confirmation)) }}>Merge</AlertDialogAction></AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>}
    {detail.permissions.close && detail.state !== "merged" && <div className="flex flex-wrap gap-2">
      {open ? <AlertDialog>
        <AlertDialogTrigger asChild><Button variant="destructive" disabled={write.busy}>Close pull request</Button></AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader><AlertDialogTitle>Close pull request?</AlertDialogTitle><AlertDialogDescription>{CLOSE_WARNING}</AlertDialogDescription></AlertDialogHeader>
          <AlertDialogFooter><AlertDialogCancel>Cancel</AlertDialogCancel><AlertDialogAction variant="destructive" disabled={write.busy} onClick={() => { void write.run(() => client.state(request, "closed")) }}>Close pull request</AlertDialogAction></AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog> : <Button variant="outline" disabled={write.busy} onClick={() => { void write.run(() => client.state(request, "open")) }}>Reopen pull request</Button>}
      {open && capabilities.drafts && <Button variant="outline" disabled={write.busy} onClick={() => { void write.run(() => client.state(request, detail.draft ? "ready" : "draft")) }}>{detail.draft ? "Ready for review" : "Convert to draft"}</Button>}
    </div>}
  </div>
}
