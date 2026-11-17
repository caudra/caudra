import { EllipsisVerticalIcon } from "lucide-react"
import { useId, useRef, useState, type KeyboardEvent, type MouseEvent } from "react"

import { EDGE_PX, FactList } from "@/chat/count-details"
import type { RowFacts } from "@/chat/count-facts"
import { Button } from "@/components/ui/button"
import { Popover, PopoverBody, PopoverContent, PopoverHeader, PopoverTrigger } from "@/components/ui/popover"
import "@/chat/row-details.css"

export const DETAILS_TITLE = "Details"
const MENU_KEY = "ContextMenu"
const SHIFTED_MENU_KEY = "F10"

/** Where a row's ⋮ sits: in the lane's padding in front of the row, or at
 * the end of its first line. A finger, or a lane too narrow for the gutter,
 * always gets the end of the line. */
export type DetailsPlacement = "gutter" | "trailing"

export const detailsLabel = (row: string) => `Details for ${row}`

const saysAnything = ({ facts, notes = [] }: RowFacts) => facts.length > 0 || notes.length > 0

/** Whether the details are open (`control`, for `RowDetails`), and the
 * handlers for the row (`row`) that open them from Shift+F10 or the
 * context-menu key. The browser's own menu that such a key raises next is
 * held back; one a mouse raises never is, since a press clears the hold. The
 * innermost row with details takes the key, and a row with none leaves it to
 * the row around it. */
export function useRowDetailsKey(details: RowFacts) {
  const [open, setOpen] = useState(false)
  const keyed = useRef(false)
  const said = saysAnything(details)
  const row = {
    onKeyDown: (event: KeyboardEvent) => {
      if (!said || event.defaultPrevented || !(event.key === MENU_KEY || (event.shiftKey && event.key === SHIFTED_MENU_KEY))) return
      event.preventDefault()
      keyed.current = true
      setOpen(true)
    },
    onContextMenu: (event: MouseEvent) => {
      if (keyed.current) event.preventDefault()
      keyed.current = false
    },
    onPointerDown: () => {
      keyed.current = false
    },
  }
  return { row, control: { open, onOpenChange: setOpen } }
}

/** A row's ⋮ and the details it opens on a click or tap, never on hover. A
 * row with nothing to say draws none. `label` names the row for a screen reader. */
export function RowDetails({
  facts,
  notes = [],
  label,
  placement,
  open,
  onOpenChange,
}: RowFacts & {
  label: string
  placement: DetailsPlacement
  open?: boolean
  onOpenChange?: (open: boolean) => void
}) {
  const title = useId()
  if (!saysAnything({ facts, notes })) return null
  return (
    <Popover open={open} onOpenChange={onOpenChange}>
      <PopoverTrigger asChild>
        <Button type="button" variant="ghost" size="icon-xs" className="row-details text-muted-foreground pointer-coarse:size-11" data-placement={placement} data-testid="row-details" aria-label={detailsLabel(label)}>
          <EllipsisVerticalIcon aria-hidden />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="start" collisionPadding={EDGE_PX} className="w-60 p-3 text-xs" data-testid="row-details-panel" aria-labelledby={title}>
        <PopoverHeader className="text-xs">
          <p id={title} className="font-medium">
            {DETAILS_TITLE}
          </p>
        </PopoverHeader>
        <PopoverBody className="-mx-3 space-y-2.5 px-3">
          {facts.length > 0 && <FactList facts={facts} />}
          {notes.map((note) => (
            <p key={note} className="text-muted-foreground">
              {note}
            </p>
          ))}
        </PopoverBody>
      </PopoverContent>
    </Popover>
  )
}
