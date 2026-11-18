import { useEffect, useMemo, useState } from "react"
import { toast } from "sonner"

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import { boardApi, type Board, type BoardApi, type BoardCard } from "@/board/api"
import { PickList } from "./pick-list"

type CardPickerProps = {
  client: ReturnType<typeof workbenchClient>
  title: string
  description: string
  /** Whether `card` is already linked, so the list leaves it out. */
  linked: (card: BoardCard) => boolean
  link: (api: BoardApi, card: BoardCard) => Promise<Board>
  close: () => void
}

/** Picks a card of the worktree's board to link something to. Archived cards are left out. */
export function CardPicker({ client, title, description, linked, link, close }: CardPickerProps) {
  const api = useMemo(() => boardApi(client), [client])
  const [board, setBoard] = useState<Board | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const returnFocus = useFocusReturn(true)
  useEffect(() => { api.board().then(setBoard, (failure: unknown) => setError(errorMessage(failure))) }, [api])
  const cards = board?.cards.filter(card => card.archivedAt === null && !linked(card)) ?? null
  const lanes = new Map(board?.lanes.map(lane => [lane.id, lane.name]))
  const pick = (id: string) => {
    const card = cards?.find(item => item.id === id)
    if (busy || !card) return
    setBusy(true)
    link(api, card).then(() => { toast.success(`Linked to ${card.title}`); close() }, (failure: unknown) => setError(errorMessage(failure))).finally(() => setBusy(false))
  }
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent className="sm:max-w-md" onCloseAutoFocus={returnFocus}>
      <DialogHeader>
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{description}</DialogDescription>
      </DialogHeader>
      <PickList label="Cards" items={error === null ? cards?.map(card => ({ id: card.id, label: card.title, detail: lanes.get(card.lane) })) ?? null : []}
        empty={board?.cards.length ? "No other cards" : "No cards on this board yet"} pick={pick} disabled={busy} />
      {error && <p role="alert" className="whitespace-pre-wrap break-words text-sm text-destructive">{error}</p>}
    </DialogContent>
  </Dialog>
}
