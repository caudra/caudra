import { useState } from "react"

import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { PlacementReviewDialog } from "#web/memory/placement-review"
import type { CollectionPatch, MemoryCollection, MemoryNote, MemoryNode, MemoryOwner } from "@/memory/api"
import { byteSize, CANCEL, noteCount, whereShown } from "@/memory/text"

export function audienceBroadens(collection: MemoryCollection, draft: CollectionPatch) {
  if (collection.sensitive && draft.sensitive === false) return true
  if (collection.everywhere) return false
  if (draft.everywhere) return true
  const folder = (subpath = "") => subpath.replace(/\/?$/, "/")
  return draft.targets?.some((target) => !collection.targets.some((old) =>
    old.project === target.project && (!old.subpath || folder(target.subpath).startsWith(folder(old.subpath))),
  )) ?? false
}

export function AudienceImpact({ collection, draft, add = [] }: { collection: MemoryCollection & { notes?: MemoryNote[] }; draft?: CollectionPatch; add?: readonly MemoryNode[] }) {
  const after = { ...collection, ...draft }
  return <div className="space-y-2 break-words text-sm" data-testid="memory-audience-impact">
    <p>These changes affect the {noteCount(collection.note_count)} already in {collection.id} ({byteSize(collection.bytes)}), not just future notes.</p>
    {!!collection.notes?.length && <details><summary>Existing notes</summary><ul className="max-h-40 overflow-auto font-mono">{collection.notes.map(({ name }) => <li key={name}>{name}</li>)}</ul></details>}
    <p>Current project access: {whereShown(collection)}{collection.sensitive && " (confirmed folders only)"}. Current sync nodes: {collection.members.map((node) => node.label).join(", ") || "none"}.</p>
    {draft && <p>After saving: {whereShown(after)}{after.sensitive ? " (confirmed folders only)" : " (no confirmed-folder requirement)"}.</p>}
    {add.length > 0 && <p>The existing notes will also sync to: {add.map((node) => node.label).join(", ")}. Offline nodes receive them when they reconnect.</p>}
  </div>
}

export function AudiencePreflight({ owner, collection, draft, onApply, onClose }: { owner: MemoryOwner; collection: MemoryCollection; draft: CollectionPatch; onApply: () => void; onClose: () => void }) {
  const [preview, setPreview] = useState(false)
  if (preview) return <PlacementReviewDialog owner={owner} collection={collection} draft={draft} onClose={() => setPreview(false)} />
  return <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>Who can see these notes?</DialogTitle>
        <DialogDescription>Review note placement with the proposed settings, or save them now.</DialogDescription>
      </DialogHeader>
      <DialogBody><AudienceImpact collection={collection} draft={draft} /></DialogBody>
      <DialogFooter>
        <Button variant="outline" onClick={onClose}>{CANCEL}</Button>
        <Button variant="outline" onClick={() => setPreview(true)} data-testid="memory-audience-review">Review first</Button>
        <Button onClick={onApply} data-testid="memory-audience-apply">Save settings</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>
}
