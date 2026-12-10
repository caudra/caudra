import { useEffect, useId, useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { accessChange } from "@/headless/use-memory-bulk"
import { memoryRefusal, type MemoryCollections } from "@/headless/use-memory-collections"
import type { MemoryCatalog, MemoryCollection } from "@/memory/api"
import { destinations, moveThenDelete, previewDelete, type DeletePlan, type Destination } from "@/memory/delete-flow"
import { CANCEL, DELETE, deleted, deleteCollectionDetail, deleteNotesToo, deleteTitle, gainAccess, loseAccess, noteCount, SAME_NODES, whereShown } from "@/memory/text"

const reach = (collection: MemoryCollection) => collection.kind === "local" ? `local to ${collection.project}` : `${whereShown(collection)}${collection.sensitive ? " (confirmed folders only)" : ""}`

function MoveReview({ plan }: { plan: DeletePlan }) {
  const { gain, lose } = accessChange(plan.source, plan.target)
  return <div className="space-y-2 break-words text-sm" data-testid="memory-delete-preview">
    <p>Move {noteCount(plan.source.notes.length)} to {plan.target.kind === "local" ? `local (${plan.target.project})` : plan.target.id}, then delete the empty collection.</p>
    <p>Project access: {reach(plan.source)} → {reach(plan.target)}.</p>
    {gain.length > 0 && <p>{gainAccess(gain.map((n) => n.label))}</p>}
    {lose.length > 0 && <p>{loseAccess(lose.map((n) => n.label))}</p>}
    {!gain.length && !lose.length && <p>{SAME_NODES}</p>}
    {plan.collisions.length > 0 && <Notice tone="warning">Nothing can move until these name collisions are resolved: {plan.collisions.join(", ")}.</Notice>}
  </div>
}

export function DeleteCollectionDialog({ memory, catalog, collection, onClose, error, setError }: { memory: MemoryCollections; catalog: MemoryCatalog; collection: MemoryCollection; onClose: () => void; error: string; setError: (message: string) => void }) {
  const id = useId()
  const [withNotes, setWithNotes] = useState(false)
  const [moving, setMoving] = useState(false)
  const [choices, setChoices] = useState<Destination[] | null>(null)
  const [index, setIndex] = useState("")
  const [plan, setPlan] = useState<DeletePlan | null>(null)
  const [busy, setBusy] = useState(false)
  const { client } = memory
  useEffect(() => {
    if (!moving) return
    const abort = new AbortController()
    setChoices(null)
    setIndex("")
    setPlan(null)
    void destinations(client, catalog, collection, abort.signal).then((options) => { if (!abort.signal.aborted) setChoices(options) }, (e: unknown) => { if (!abort.signal.aborted) setError(memoryRefusal(e)) })
    return () => abort.abort()
  }, [moving, client, catalog, collection, setError])
  const review = async () => {
    const to = index && choices?.[Number(index)]
    if (!to) return
    setBusy(true)
    setError("")
    try { setPlan(await previewDelete(client, catalog.revision, collection, to)) } catch (e) { setError(memoryRefusal(e)) } finally { setBusy(false) }
  }
  const run = async () => {
    if (busy || (moving ? !plan || plan.collisions.length > 0 : collection.note_count > 0 && !withNotes)) return
    setBusy(true)
    setError("")
    try {
      if (moving) {
        if (!plan) return
        await moveThenDelete(client, plan)
      } else {
        if (!collection.generation) throw new Error("Reload to verify which collection will be deleted.")
        await client.remove(collection.id, collection.revision, withNotes, collection.generation)
      }
      memory.changed(deleted(collection.id))
      onClose()
    } catch (e) {
      setPlan(null)
      setError(`${memoryRefusal(e, "The collection changed. Review it again.")}${moving ? " Check the source and destination; notes already moved stay there." : ""}`)
      memory.reload()
    } finally { setBusy(false) }
  }
  return <Dialog open onOpenChange={(open) => { if (!open && !busy) onClose() }}>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>{deleteTitle(collection.id)}</DialogTitle>
        <DialogDescription>{deleteCollectionDetail(collection.members.map((member) => member.label))}</DialogDescription>
      </DialogHeader>
      <DialogBody className="space-y-3">
        {collection.note_count > 0 && !moving && <>
          <Button variant="outline" disabled={busy} onClick={() => { setWithNotes(false); setMoving(true) }} data-testid="memory-delete-move-open">Keep notes: move to another collection</Button>
          <div className="flex items-center gap-2"><Checkbox id={id} disabled={busy} checked={withNotes} onCheckedChange={(checked) => setWithNotes(checked === true)} data-testid="memory-delete-notes-too"/><Label htmlFor={id}>{deleteNotesToo(collection.note_count)}</Label></div>
        </>}
        {moving && <>
          <Label htmlFor={id}>Destination in the same project</Label>
          <select id={id} value={index} disabled={busy || !choices?.length} className="block w-full rounded border bg-background p-2" onChange={(e) => { setIndex(e.target.value); setPlan(null); setError("") }} data-testid="memory-delete-destination">
            <option value="" disabled>Choose a destination</option>
            {choices?.map(({ collection: c, project, label }, i) => <option key={`${project}/${c.id}`} value={i}>{c.kind === "local" ? `Local: ${c.project}` : c.id} — {label}</option>)}
          </select>
          {choices?.length === 0 && <p>No other collection is visible in the same project.</p>}
          {!choices && !error && <p role="status">Checking available destinations…</p>}
          {plan && <MoveReview plan={plan} />}
        </>}
        {error && <Notice tone="danger" role="alert">{error}</Notice>}
      </DialogBody>
      <DialogFooter>
        <Button variant="outline" disabled={busy} onClick={onClose}>{CANCEL}</Button>
        {moving && !plan ? <Button disabled={!index || busy} onClick={() => void review()} data-testid="memory-delete-review">Review move</Button> :
          <Button disabled={busy || (moving ? !!plan?.collisions.length : collection.note_count > 0 && !withNotes)} variant="destructive" onClick={() => void run()} data-testid="memory-delete-confirm">{moving ? "Move notes and delete collection" : withNotes ? "Delete collection and notes" : DELETE}</Button>}
      </DialogFooter>
    </DialogContent>
  </Dialog>
}
