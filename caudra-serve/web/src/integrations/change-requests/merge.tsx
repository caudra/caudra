import { useId, useState } from "react"
import { ChevronDownIcon } from "lucide-react"
import { toast } from "sonner"
import { AlertDialog, AlertDialogBody, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "#web/components/ui/alert-dialog"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { useApp } from "@/store"
import type { Capabilities, ChangeRequestDetail, MergeInput, RequestRef } from "@/integrations/schema"
import { IntegrationFailure } from "../parts"
import type { WriteAction } from "./use-write"
import { defaultMethod, lastMethod, METHOD_LABELS, primaryAction, rememberMethod } from "./actions-model"
import { ConfirmButton } from "./confirm-button"

export const AUTO_MERGE_ENABLED = "Auto-merge enabled"
export const AUTO_MERGE_DISABLED = "Auto-merge disabled"
export const mergeWarning = (noun: string) => `This merges the ${noun} into its base branch. This action cannot be undone here.`

export function MergeControls({ request, detail, capabilities, write }: { request: RequestRef; detail: ChangeRequestDetail; capabilities: Capabilities; write: WriteAction }) {
  const client = useApp(state => state.integrationsClient)
  const id = useId()
  const methods = detail.merge_methods ?? capabilities.merge_methods
  const [chosen, setChosen] = useState(() => defaultMethod(methods, lastMethod(request)))
  const [confirmation, setConfirmation] = useState<MergeInput | null>(null)
  const method = defaultMethod(methods, chosen ?? null)
  const open = detail.state === "open"
  const noun = capabilities.change_request_noun ?? "change request"
  const primary = primaryAction(detail, capabilities)
  const canMerge = detail.permissions.merge && open && !detail.draft && detail.mergeable !== "conflicted" && !!method
  const canAuto = capabilities.auto_merge && detail.viewer.can_merge && open
  const enableAuto = canAuto && canMerge && (detail.auto_merge_allowed || detail.merge_queue)
  const showMerge = () => { if (canMerge && method && !detail.merge_queue) setConfirmation({ method, title: method === "rebase" ? null : detail.title, message: method === "rebase" ? null : "", expected_head_sha: detail.head_sha }) }
  const autoMerge = async (enabled: boolean) => {
    if ((enabled && !method) || !(enabled ? enableAuto : canAuto)) return
    if (await write.run(() => client.setAutoMerge(request, { method: enabled ? method! : null, expected_head_sha: detail.head_sha }))) {
      if (enabled && method) rememberMethod(request, method)
      toast.success(enabled ? AUTO_MERGE_ENABLED : AUTO_MERGE_DISABLED)
    }
  }
  const merge = async () => {
    if (!confirmation || !canMerge || detail.merge_queue || !methods.includes(confirmation.method)) return
    if (await write.run(() => client.merge(request, confirmation))) { rememberMethod(request, confirmation.method); setConfirmation(null) }
  }
  return <div className="space-y-3">
    <div className="space-y-2 rounded border p-3">
      {detail.permissions.merge && open && method && <>
        <label htmlFor={`${id}-method`}>Merge method</label>
        <select id={`${id}-method`} value={method} disabled={write.busy} onChange={event => { const chosen = methods.find(method => method === event.target.value); if (chosen) setChosen(chosen) }} className="block min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11">
          {methods.map(method => <option key={method} value={method}>{METHOD_LABELS[method]}</option>)}
        </select>
      </>}
      <div className="flex flex-wrap items-center gap-2">
        {primary === "merged" && <span className="text-muted-foreground">Merged</span>}
        {primary === "closed" && (detail.permissions.close ? <Button variant="outline" disabled={write.busy} className="pointer-coarse:min-h-11" onClick={() => { void write.run(() => client.state(request, "open")) }}>Reopen {noun}</Button> : <span className="text-muted-foreground">Closed</span>)}
        {primary === "conflicted" && <Button disabled>Resolve conflicts before merging</Button>}
        {primary === "draft" && capabilities.drafts && detail.permissions.close && <Button disabled={write.busy} className="pointer-coarse:min-h-11" onClick={() => { void write.run(() => client.state(request, "ready")) }}>Ready for review</Button>}
        {primary === "auto_merge" && <Button disabled>Auto-merge ({METHOD_LABELS[detail.auto_merge!.method].toLowerCase()})</Button>}
        {primary === "enable_auto_merge" && detail.permissions.merge && <Button disabled={write.busy || !enableAuto} className="pointer-coarse:min-h-11" onClick={() => { void autoMerge(true) }}>Enable auto-merge</Button>}
        {primary === "merge" && detail.permissions.merge && method && <Button disabled={write.busy || !canMerge} className="pointer-coarse:min-h-11" onClick={showMerge}>Merge {noun}</Button>}
        {(canMerge || (canAuto && detail.auto_merge)) && <DropdownMenu><DropdownMenuTrigger asChild><Button variant="outline" size="icon" disabled={write.busy} aria-label="Merge options" className="pointer-coarse:min-h-11 pointer-coarse:min-w-11"><ChevronDownIcon className="size-4" /></Button></DropdownMenuTrigger>
          <DropdownMenuContent>
            {canMerge && !detail.merge_queue && <DropdownMenuItem onSelect={showMerge} className="pointer-coarse:min-h-11">Merge now</DropdownMenuItem>}
            {enableAuto && !detail.auto_merge && <DropdownMenuItem onSelect={() => { void autoMerge(true) }} className="pointer-coarse:min-h-11">Enable auto-merge</DropdownMenuItem>}
            {canAuto && detail.auto_merge && <DropdownMenuItem onSelect={() => { void autoMerge(false) }} className="pointer-coarse:min-h-11">Disable auto-merge</DropdownMenuItem>}
          </DropdownMenuContent>
        </DropdownMenu>}
      </div>
      <AlertDialog open={confirmation !== null} onOpenChange={open => { if (!open) setConfirmation(null) }}>
        <AlertDialogContent>
          <AlertDialogHeader><AlertDialogTitle>Merge {noun}?</AlertDialogTitle><AlertDialogDescription>{mergeWarning(noun)}</AlertDialogDescription></AlertDialogHeader>
          {(write.error != null || (confirmation && confirmation.method !== "rebase")) && <AlertDialogBody className="flex flex-col gap-2">
            {write.error != null && <IntegrationFailure error={write.error} />}
            {confirmation && confirmation.method !== "rebase" && <>
              <label htmlFor={`${id}-title`}>Commit title</label><Input id={`${id}-title`} value={confirmation.title ?? ""} disabled={write.busy} onChange={event => setConfirmation({ ...confirmation, title: event.target.value })} />
              <label htmlFor={`${id}-message`}>Commit message</label><Textarea id={`${id}-message`} value={confirmation.message ?? ""} disabled={write.busy} onChange={event => setConfirmation({ ...confirmation, message: event.target.value })} />
            </>}
          </AlertDialogBody>}
          <AlertDialogFooter><AlertDialogCancel disabled={write.busy}>Cancel</AlertDialogCancel><ConfirmButton label="Merge" confirmation="Confirm merge?" disabled={write.busy || !canMerge || detail.merge_queue || !confirmation || !methods.includes(confirmation.method)} action={() => { void merge() }} /></AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
    {detail.permissions.close && open && <div className="flex flex-wrap gap-2">
      <ConfirmButton label={`Close ${noun}`} confirmation="Confirm close?" variant="destructive" disabled={write.busy} action={() => { void write.run(() => client.state(request, "closed")) }} />
      {capabilities.drafts && !detail.draft && <Button variant="outline" disabled={write.busy} className="pointer-coarse:min-h-11" onClick={() => { void write.run(() => client.state(request, "draft")) }}>Convert to draft</Button>}
    </div>}
  </div>
}
