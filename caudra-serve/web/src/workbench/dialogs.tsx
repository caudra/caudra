import { useState, type ReactNode } from "react"

import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { errorMessage } from "@/lib/error-message"

export type ActionDialog = {
  title: string
  description: ReactNode
  action: string
  initial?: string
  /** The name of the field `initial` fills, a worktree path when unset. */
  label?: string
  /** The name of a second, optional field, whose text `run` gets after the first's. */
  note?: string
  destructive?: boolean
  run: (value: string, note: string) => Promise<void>
  /** Another way to go on, offered beside `action`. */
  secondary?: { action: string; run: () => Promise<void> }
}

export function WorkbenchDialog({ action, close }: { action: ActionDialog; close: () => void }) {
  const [value, setValue] = useState(action.initial ?? "")
  const [note, setNote] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const { secondary } = action
  const perform = (run: () => Promise<void>) => {
    if (busy) return
    setBusy(true)
    void run().then(close).catch(error => setError(errorMessage(error))).finally(() => setBusy(false))
  }
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="workbench" showCloseButton={!busy}>
      <DialogForm onSubmit={event => { event.preventDefault(); perform(() => action.run(value, note)) }}>
        <DialogHeader><DialogTitle>{action.title}</DialogTitle><DialogDescription className="break-words">{action.description}</DialogDescription></DialogHeader>
        {(action.initial !== undefined || action.note !== undefined || error) && <DialogBody className="space-y-4">
          {action.initial !== undefined && <Input autoFocus aria-label={action.label ?? "Path relative to worktree"} value={value} onChange={event => setValue(event.target.value)} required disabled={busy} autoCapitalize="none" autoCorrect="off" autoComplete="off" spellCheck={false} />}
          {action.note !== undefined && <Input aria-label={action.note} placeholder={action.note} value={note} onChange={event => setNote(event.target.value)} disabled={busy} />}
          {error && <p role="alert" className="whitespace-pre-wrap break-words text-destructive">{error}</p>}
        </DialogBody>}
        <DialogFooter>
          <Button className="min-h-11" variant="outline" type="button" disabled={busy} onClick={close}>Cancel</Button>
          {secondary && <Button className="min-h-11" variant="outline" type="button" disabled={busy} onClick={() => perform(secondary.run)}>{secondary.action}</Button>}
          <Button className="min-h-11" variant={action.destructive ? "destructive" : "default"} type="submit" disabled={busy}>{busy ? "Working…" : action.action}</Button>
        </DialogFooter>
      </DialogForm>
    </DialogContent>
  </Dialog>
}
