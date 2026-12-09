import { useId } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import type { MemoryBulk } from "@/headless/use-memory-bulk"
import type { MemoryCollection } from "@/memory/api"
import { BACK, CANCEL, COLLISIONS, gainAccess, LOCAL_BADGE, loseAccess, MOVE, MOVE_DETAIL, MOVE_TARGET, moveTitle, projectName, MOVING, REVIEW, SAME_NODES } from "@/memory/text"

const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"

export const collectionTitle = (collection: MemoryCollection) => (collection.kind === "local" ? `${projectName(collection.project ?? collection.id)} (${LOCAL_BADGE})` : collection.id)

/** Moves the chosen notes to another collection: pick it, review the names it holds already, which stay, and the
 * nodes that gain or lose the notes, then move. */
export function MoveDialog({ bulk, from, collections }: { bulk: MemoryBulk; from: string; collections: readonly MemoryCollection[] }) {
  const id = useId()
  const targets = collections.filter((collection) => collection.id !== from)
  const moving = bulk.notes.length - bulk.collisions.length
  const access = bulk.access
  return (
    <Dialog open={bulk.moving} onOpenChange={(open) => { if (!open) bulk.close() }}>
      <DialogContent className={SHEET} data-testid="memory-move">
        <DialogHeader>
          <DialogTitle>{moveTitle(bulk.notes.length)}</DialogTitle>
          <DialogDescription>{MOVE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {bulk.step === "choose" && (
            <div className="flex flex-col gap-1 text-sm">
              <Label htmlFor={id}>{MOVE_TARGET}</Label>
              <Select value={bulk.to ?? ""} onValueChange={bulk.setTo}>
                <SelectTrigger id={id} className="pointer-coarse:min-h-11" data-testid="memory-move-target">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {targets.map((collection) => <SelectItem key={collection.id} value={collection.id}>{collectionTitle(collection)}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
          )}
          {bulk.step !== "choose" && (
            <div className="flex flex-col gap-2 text-sm" data-testid="memory-move-review">
              {bulk.collisions.length > 0 && (
                <Notice tone="warning" data-testid="memory-move-collisions">
                  <p>{COLLISIONS}</p>
                  <ul className="font-mono">{bulk.collisions.map((name) => <li key={name} data-testid="memory-move-collision">{name}</li>)}</ul>
                </Notice>
              )}
              {access !== null && access.gain.length > 0 && <p data-testid="memory-move-gain">{gainAccess(access.gain.map((node) => node.label))}</p>}
              {access !== null && access.lose.length > 0 && <p data-testid="memory-move-lose">{loseAccess(access.lose.map((node) => node.label))}</p>}
              {access !== null && access.gain.length + access.lose.length === 0 && <p className="text-muted-foreground">{SAME_NODES}</p>}
            </div>
          )}
          {bulk.failure && <Notice tone="danger" role="alert" data-testid="memory-move-failed">{bulk.failure}</Notice>}
        </DialogBody>
        <DialogFooter>
          {bulk.step === "choose" ? (
            <>
              <Button variant="outline" onClick={bulk.close} className="pointer-coarse:min-h-11">{CANCEL}</Button>
              <Button disabled={bulk.to === null} onClick={() => void bulk.review()} className="pointer-coarse:min-h-11" data-testid="memory-move-review-open">{REVIEW}</Button>
            </>
          ) : (
            <>
              <Button variant="outline" disabled={bulk.step === "running"} onClick={bulk.back} className="pointer-coarse:min-h-11">{BACK}</Button>
              <Button disabled={bulk.step === "running" || moving === 0} onClick={() => void bulk.move()} className="pointer-coarse:min-h-11" data-testid="memory-move-confirm">{bulk.step === "running" ? MOVING : MOVE}</Button>
            </>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
