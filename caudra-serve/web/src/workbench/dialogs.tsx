import { useState } from "react"

import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { errorMessage } from "./model"

export type ActionDialog = { title: string; description: string; action: string; initial?: string; destructive?: boolean; run: (value: string) => Promise<void> }

export function WorkbenchDialog({ action, close }: { action: ActionDialog; close: () => void }) {
  const [value, setValue] = useState(action.initial ?? "")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="workbench" showCloseButton={!busy}>
      <form onSubmit={event => {
        event.preventDefault()
        if (busy) return
        setBusy(true)
        void action.run(value).then(close).catch(error => setError(errorMessage(error))).finally(() => setBusy(false))
      }} className="space-y-4">
        <DialogHeader><DialogTitle>{action.title}</DialogTitle><DialogDescription className="break-words">{action.description}</DialogDescription></DialogHeader>
        {action.initial !== undefined && <Input autoFocus aria-label="Path relative to worktree" value={value} onChange={event => setValue(event.target.value)} required disabled={busy} autoCapitalize="none" autoCorrect="off" spellCheck={false} />}
        {error && <p role="alert" className="whitespace-pre-wrap break-words text-destructive">{error}</p>}
        <DialogFooter>
          <Button className="min-h-11" variant="outline" type="button" disabled={busy} onClick={close}>Cancel</Button>
          <Button className="min-h-11" variant={action.destructive ? "destructive" : "default"} type="submit" disabled={busy}>{busy ? "Working…" : action.action}</Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>
}
