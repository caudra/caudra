import { EllipsisVerticalIcon } from "lucide-react"
import { useId, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react"

import { EDGE_PX, FactList } from "#web/chat/count-details"
import type { RowFacts } from "@/chat/count-facts"
import { DETAIL_LABELS } from "@/chat/tools/model"
import { detailsLabel, DETAILS_TITLE } from "@/chat/row-actions"
import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import "#web/chat/row-details.css"

const MENU_KEY = "ContextMenu"
const SHIFTED_MENU_KEY = "F10"

/** Where a row's ⋮ sits: in the lane's padding in front of the row, or at
 * the end of its first line. A finger, or a lane too narrow for the gutter,
 * always gets the end of the line. */
export type DetailsPlacement = "gutter" | "trailing"

const BROWSER_MENU_TARGET = 'a, img, input, textarea, [contenteditable]:not([contenteditable="false"]), .cm-editor, .monaco-editor'
type Offset = { align: number; side: number }

export function browserContextMenu(target: EventTarget | null): boolean {
  return !!document.getSelection()?.toString() || (target instanceof Element && target.closest(BROWSER_MENU_TARGET) !== null)
}

const saysAnything = ({ facts, notes = [] }: RowFacts) => facts.length > 0 || notes.length > 0

export function useRowDetailsKey(details: RowFacts, actions = false) {
  const [open, setOpen] = useState(false)
  const [offset, setOffset] = useState<Offset | null>(null)
  const keyed = useRef(false)
  const said = actions || saysAnything(details)
  const row = {
    onKeyDown: (event: KeyboardEvent) => {
      if (!event.currentTarget.contains(event.target as Node)) return
      if (!said || event.defaultPrevented || !(event.key === MENU_KEY || (event.shiftKey && event.key === SHIFTED_MENU_KEY))) return
      event.preventDefault()
      event.stopPropagation()
      keyed.current = true
      setOffset(null)
      setOpen(true)
    },
    onContextMenu: (event: MouseEvent) => {
      if (!event.currentTarget.contains(event.target as Node)) return
      if (event.defaultPrevented || !said) return
      if (keyed.current) {
        event.preventDefault()
        event.stopPropagation()
      } else if (!browserContextMenu(event.target)) {
        event.preventDefault()
        event.stopPropagation()
        const trigger = event.currentTarget.querySelector('[data-testid="row-details"]')?.getBoundingClientRect()
        setOffset(trigger ? { align: event.clientX - trigger.left, side: event.clientY - trigger.bottom } : null)
        setOpen(true)
      }
      keyed.current = false
    },
    onPointerDown: () => {
      keyed.current = false
    },
  }
  return { row, control: { open, offset, onOpenChange: (value: boolean) => {
    setOpen(value)
    if (!value) setOffset(null)
  } } }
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
  offset,
  children,
  restoreFocus = true,
  testId = "row-details",
}: RowFacts & {
  label: string
  placement: DetailsPlacement
  open?: boolean
  onOpenChange?: (open: boolean) => void
  offset?: Offset | null
  children?: ReactNode
  restoreFocus?: boolean
  testId?: string
}) {
  const title = useId()
  const description = useId()
  const shown = facts.filter(fact => fact.label !== DETAIL_LABELS.call)
  const described = saysAnything({ facts: shown, notes })
  if (!children && !described) return null
  return (
    <DropdownMenu open={open} onOpenChange={onOpenChange} modal={false}>
      <DropdownMenuTrigger asChild>
        <Button type="button" variant="ghost" size="icon-xs" className="row-details text-muted-foreground pointer-coarse:size-11" data-placement={placement} data-testid={testId} aria-label={detailsLabel(label)}>
          <EllipsisVerticalIcon aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="start"
        alignOffset={offset?.align}
        sideOffset={offset?.side}
        collisionPadding={EDGE_PX}
        className="row-menu w-72 text-xs"
        data-testid="row-details-panel"
        aria-labelledby={title}
        aria-describedby={described ? description : undefined}
        onCloseAutoFocus={(event) => { if (!restoreFocus) event.preventDefault() }}
      >
        <DropdownMenuLabel id={title} className="sr-only">{DETAILS_TITLE}</DropdownMenuLabel>
        {described && <div id={description} className="space-y-2 px-2 py-1.5">
          {shown.length > 0 && <FactList facts={shown} />}
          {notes.map((note) => (
            <p key={note} className="text-muted-foreground">
              {note}
            </p>
          ))}
        </div>}
        {described && children && <DropdownMenuSeparator />}
        {children}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
