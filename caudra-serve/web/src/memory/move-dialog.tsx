import { useId } from "react"
import { FolderInputIcon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { BusyIcon } from "#web/memory/busy-icon"
import type { MemoryMove } from "@/headless/use-memory-bulk"
import type { MemoryCollection } from "@/memory/api"
import { CANCEL, CHOOSE_DESTINATION, COLLISIONS, collectionTitle, gainAccess, loseAccess, MOVE, MOVE_DETAIL, MOVE_TARGET, moveTitle, MOVING, READING_TARGET, SAME_NODES } from "@/memory/text"

export const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"

/** Moves some notes to another collection in one step: once a target is picked, the names it holds already, which
 * stay where they are, and the nodes that gain or lose the notes show before Move. */
export function MoveDialog({ move, from, collections }: { move: MemoryMove; from: string; collections: readonly MemoryCollection[] }) {
  const id = useId()
  const targets = collections.filter((collection) => collection.id !== from)
  const { access } = move
  return (
    <Dialog open={move.open} onOpenChange={(open) => { if (!open && !move.running) move.close() }}>
      <DialogContent className={SHEET} data-testid="memory-move">
        <DialogHeader>
          <DialogTitle>{moveTitle(move.notes.length)}</DialogTitle>
          <DialogDescription>{MOVE_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          <div className="flex flex-col gap-1 text-sm">
            <Label htmlFor={id}>{MOVE_TARGET}</Label>
            <Select value={move.to ?? ""} disabled={move.running} onValueChange={(picked) => void move.pick(picked)}>
              <SelectTrigger id={id} className="pointer-coarse:min-h-11" data-testid="memory-move-target">
                <SelectValue placeholder={CHOOSE_DESTINATION} />
              </SelectTrigger>
              <SelectContent>
                {targets.map((collection) => <SelectItem key={collection.id} value={collection.id}>{collectionTitle(collection, collections)}</SelectItem>)}
              </SelectContent>
            </Select>
          </div>
          {move.loading && <p role="status" className="text-sm text-muted-foreground">{READING_TARGET}</p>}
          {move.target !== null && (
            <div className="flex flex-col gap-2 text-sm" data-testid="memory-move-review">
              {move.collisions.length > 0 && (
                <Notice tone="warning" data-testid="memory-move-collisions">
                  <p>{COLLISIONS}</p>
                  <ul className="font-mono">{move.collisions.map((name) => <li key={name} data-testid="memory-move-collision">{name}</li>)}</ul>
                </Notice>
              )}
              {access !== null && access.gain.length > 0 && <p data-testid="memory-move-gain">{gainAccess(access.gain.map((node) => node.label))}</p>}
              {access !== null && access.lose.length > 0 && <p data-testid="memory-move-lose">{loseAccess(access.lose.map((node) => node.label))}</p>}
              {access !== null && access.gain.length + access.lose.length === 0 && <p className="text-muted-foreground">{SAME_NODES}</p>}
            </div>
          )}
          {move.failure && <Notice tone="danger" role="alert" data-testid="memory-move-failed">{move.failure}</Notice>}
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" disabled={move.running} onClick={move.close} className="pointer-coarse:min-h-11"><XIcon />{CANCEL}</Button>
          <Button disabled={move.running || move.movable === 0} onClick={() => void move.move()} className="pointer-coarse:min-h-11" data-testid="memory-move-confirm">
            <BusyIcon busy={move.running} icon={FolderInputIcon} />{move.running ? MOVING : MOVE}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
