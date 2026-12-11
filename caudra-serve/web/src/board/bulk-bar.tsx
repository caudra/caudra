import type { ComponentType, ReactNode } from "react"
import { cn } from "cn"
import { ArchiveIcon, ArchiveRestoreIcon, ArrowRightLeftIcon, ClipboardCopyIcon, MinusIcon, PlusIcon, TagIcon, Trash2Icon, XIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuPortal, DropdownMenuSeparator,
  DropdownMenuSub, DropdownMenuSubContent, DropdownMenuSubTrigger, DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { copy } from "#web/lib/clipboard"
import type { ActionDialog } from "#web/workbench/dialogs"
import type { BoardCard, BoardLane, BulkAction } from "@/board/api"
import { COPIED_CARDS, COPY_SOURCE, cardsMarkdown } from "./markdown"

export const SELECTED_CARDS = "Selected cards"
export const MOVE_TO = "Move to"
export const LABELS = "Labels"
export const ADD_LABEL = "Add label"
export const REMOVE_LABEL = "Remove label"
export const NEW_LABEL = "New label…"
export const ARCHIVE = "Archive"
export const UNARCHIVE = "Unarchive"
export const COPY_MARKDOWN = "Copy as Markdown"
export const DELETE = "Delete…"
export const CLEAR_SELECTION = "Clear selection"

export function selectedLabel(count: number): string {
  return `${count} selected`
}

/** A button a finger can hit: square when it shows an icon alone. */
function touchSize(compact: boolean): string {
  return compact ? "shrink-0 pointer-coarse:size-11" : "shrink-0 pointer-coarse:min-h-11"
}

function counted(count: number): string {
  return count === 1 ? "1 card" : `${count} cards`
}

type BulkBarProps = {
  /** The cards picked, in the order the board shows them. */
  cards: BoardCard[]
  lanes: BoardLane[]
  /** Every label on the board, sorted. */
  labels: string[]
  /** Shows icons alone, for a narrow screen. */
  compact: boolean
  act: (action: BulkAction) => Promise<void>
  ask: (dialog: ActionDialog) => void
  clear: () => void
}

/** The actions on the cards picked together, floating over the foot of the board. */
export function BulkBar({ cards, lanes, labels, compact, act, ask, clear }: BulkBarProps) {
  const everyArchived = cards.every(card => card.archivedAt !== null)
  const held = labels.filter(label => cards.some(card => card.labels.includes(label)))
  const addable = labels.filter(label => !cards.every(card => card.labels.includes(label)))
  const run = (action: BulkAction) => () => void act(action)
  const button = (label: string, Icon: ComponentType, onClick: () => void, className?: string) =>
    <Button type="button" variant="ghost" size={compact ? "icon-sm" : "sm"} className={cn(touchSize(compact), className)} aria-label={label} title={label} onClick={onClick}>
      <Icon />{!compact && label}
    </Button>

  return <div role="toolbar" aria-label={SELECTED_CARDS} data-testid="board-bulk-bar"
    className={cn("absolute bottom-3 z-20 flex items-center gap-0.5 rounded-lg border bg-popover p-1 text-popover-foreground shadow-lg", compact ? "inset-x-2" : "left-1/2 -translate-x-1/2")}>
    <span className="shrink-0 px-2 text-sm font-medium tabular-nums" aria-live="polite">{selectedLabel(cards.length)}</span>
    <span className="flex-1" />
    <Menu label={MOVE_TO} icon={ArrowRightLeftIcon} compact={compact}>
      {lanes.map(lane => <DropdownMenuItem key={lane.id} disabled={cards.every(card => card.lane === lane.id)} onSelect={run({ action: "move", lane: lane.id })}>
        <span className="truncate">{lane.name}</span>
      </DropdownMenuItem>)}
    </Menu>
    <Menu label={LABELS} icon={TagIcon} compact={compact}>
      <DropdownMenuSub>
        <DropdownMenuSubTrigger><PlusIcon />{ADD_LABEL}</DropdownMenuSubTrigger>
        <DropdownMenuPortal>
          <DropdownMenuSubContent className="max-h-72 overflow-y-auto">
            {addable.map(label => <DropdownMenuItem key={label} onSelect={run({ action: "addLabel", label })}><span className="truncate">{label}</span></DropdownMenuItem>)}
            {addable.length > 0 && <DropdownMenuSeparator />}
            <DropdownMenuItem onSelect={() => ask({
              title: ADD_LABEL, description: `Add a label to ${counted(cards.length)}.`, action: ADD_LABEL, initial: "", label: "Label",
              run: label => act({ action: "addLabel", label }),
            })}>{NEW_LABEL}</DropdownMenuItem>
          </DropdownMenuSubContent>
        </DropdownMenuPortal>
      </DropdownMenuSub>
      <DropdownMenuSub>
        <DropdownMenuSubTrigger disabled={held.length === 0}><MinusIcon />{REMOVE_LABEL}</DropdownMenuSubTrigger>
        <DropdownMenuPortal>
          <DropdownMenuSubContent className="max-h-72 overflow-y-auto">
            {held.map(label => <DropdownMenuItem key={label} onSelect={run({ action: "removeLabel", label })}><span className="truncate">{label}</span></DropdownMenuItem>)}
          </DropdownMenuSubContent>
        </DropdownMenuPortal>
      </DropdownMenuSub>
    </Menu>
    {everyArchived
      ? button(UNARCHIVE, ArchiveRestoreIcon, run({ action: "unarchive" }))
      : button(ARCHIVE, ArchiveIcon, run({ action: "archive" }))}
    {button(COPY_MARKDOWN, ClipboardCopyIcon, () => copy(cardsMarkdown(cards, lanes), COPIED_CARDS, true, COPY_SOURCE))}
    {button(DELETE, Trash2Icon, () => ask({
      title: `Delete ${counted(cards.length)}?`, description: `Delete ${counted(cards.length)} from the board. This cannot be undone.`, action: "Delete Cards", destructive: true,
      run: () => act({ action: "delete" }),
    }), "text-destructive hover:text-destructive")}
    {button(CLEAR_SELECTION, XIcon, clear)}
  </div>
}

function Menu({ label, icon: Icon, compact, children }: { label: string; icon: ComponentType; compact: boolean; children: ReactNode }) {
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <Button type="button" variant="ghost" size={compact ? "icon-sm" : "sm"} className={touchSize(compact)} aria-label={label} title={label}>
        <Icon />{!compact && label}
      </Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="center" side="top" className="max-h-80 w-52 overflow-y-auto">{children}</DropdownMenuContent>
  </DropdownMenu>
}
