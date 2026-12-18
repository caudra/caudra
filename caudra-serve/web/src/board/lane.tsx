import { memo, useState, type DragEvent, type KeyboardEvent, type MouseEvent } from "react"
import { cn } from "cn"
import {
  ArchiveIcon, ArchiveRestoreIcon, ArrowDownIcon, ArrowLeftIcon, ArrowRightIcon, ArrowRightLeftIcon, ArrowUpIcon, CheckIcon, ClipboardCopyIcon,
  GitBranchPlusIcon, ListChecksIcon, MessageSquarePlusIcon, MessagesSquareIcon, PencilIcon, PlusIcon, SquareArrowOutUpRightIcon, Trash2Icon,
} from "lucide-react"

import { Button } from "#web/components/ui/button"
import {
  DropdownMenuCheckboxItem, DropdownMenuItem, DropdownMenuPortal, DropdownMenuSeparator,
  DropdownMenuSub, DropdownMenuSubContent, DropdownMenuSubTrigger,
} from "#web/components/ui/dropdown-menu"
import { Input } from "#web/components/ui/input"
import { pickOf, type Pick } from "#web/workbench/selection"
import type { BoardCard, BoardLane, Place } from "@/board/api"
import { ActionsMenu } from "./actions-menu"
import { dropPlace, labelTone, stepPlace } from "./model"

export const CARD_DRAG_TYPE = "application/x-caudra-board-card"
export const LANE_DRAG_TYPE = "application/x-caudra-board-lane"
export const SELECT_ALL_CARDS = "Select all cards"
export const START_SESSION = "Start session"
export const START_IN_NEW_WORKTREE = "Start in new worktree"
const MENU_BUTTON = "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100 data-[state=open]:opacity-100 pointer-coarse:opacity-100"

/** What a lane and its cards can ask the board to do. */
export interface BoardActions {
  openCard: (card: string) => void
  startSession: (card: BoardCard, fresh: boolean) => void
  copyCard: (card: BoardCard) => void
  moveCard: (card: string, lane: string, place: Place) => void
  archiveCard: (card: BoardCard, archived: boolean) => void
  deleteCard: (card: BoardCard) => void
  createCard: (lane: string, title: string) => Promise<boolean>
  renameLane: (lane: string, name: string) => void
  setLaneDone: (lane: string, done: boolean) => void
  moveLane: (lane: string, place: Place) => void
  addLane: (place: Place) => void
  deleteLane: (lane: BoardLane) => void
  /** Changes which cards are picked to change together. */
  pick: (card: string, how: Pick) => void
  /** Picks every card the lane shows, beside those picked already. */
  selectLane: (lane: string) => void
}

/** The item a drag carries, which the drop targets it is not for ignore. */
export type Dragged = { kind: "card" | "lane"; id: string }

type LaneProps = {
  lane: BoardLane
  /** Every lane, in order. */
  lanes: BoardLane[]
  /** The cards the filter shows, in order. */
  cards: BoardCard[]
  actions: BoardActions
  dragged: () => Dragged | null
  startDrag: (event: DragEvent, item: Dragged) => void
  /** Whether a linked session works now. */
  working: (session: string) => boolean
  /** The cards picked to change together. */
  selected: ReadonlySet<string>
}

/** The index among `elements` that a pointer at `position` along `axis` falls before. */
export function dropIndex(elements: Element[], position: number, axis: "x" | "y"): number {
  const found = elements.findIndex(element => {
    const box = element.getBoundingClientRect()
    return position < (axis === "y" ? box.top + box.height / 2 : box.left + box.width / 2)
  })
  return found < 0 ? elements.length : found
}

/** A lane and its cards. It renders again only when what it shows changes, not with the board. */
export const LaneColumn = memo(function LaneColumn({ lane, lanes, cards, actions, dragged, startDrag, working, selected }: LaneProps) {
  const [renaming, setRenaming] = useState(false)
  const [dropAt, setDropAt] = useState<number | null>(null)
  const ids = lanes.map(item => item.id)
  const cardIds = cards.map(card => card.id)
  const left = stepPlace(ids, lane.id, -1)
  const right = stepPlace(ids, lane.id, 1)
  const cardIndex = (event: DragEvent<HTMLUListElement>) =>
    dropIndex([...event.currentTarget.querySelectorAll("[data-card-id]")], event.clientY, "y")
  const over = (event: DragEvent<HTMLUListElement>) => {
    const item = dragged()
    if (item?.kind !== "card" || !event.dataTransfer.types.includes(CARD_DRAG_TYPE)) return
    event.preventDefault()
    event.stopPropagation()
    event.dataTransfer.dropEffect = "move"
    setDropAt(cardIndex(event))
  }
  const drop = (event: DragEvent<HTMLUListElement>) => {
    const item = dragged()
    if (item?.kind !== "card") return
    event.preventDefault()
    event.stopPropagation()
    const place = dropPlace(cardIds, item.id, cardIndex(event))
    setDropAt(null)
    if (place !== null) actions.moveCard(item.id, lane.id, place)
  }
  const rename = (name: string) => {
    setRenaming(false)
    if (name.trim() && name.trim() !== lane.name) actions.renameLane(lane.id, name.trim())
  }
  return <section aria-label={lane.name} data-lane-id={lane.id} data-testid="board-lane"
    className="group/lane flex max-h-full w-72 shrink-0 flex-col rounded-lg border bg-muted/40 pointer-coarse:w-[85vw] pointer-coarse:max-w-80">
    <header draggable={!renaming} onDragStart={event => startDrag(event, { kind: "lane", id: lane.id })}
      className="group flex min-h-10 shrink-0 cursor-grab items-center gap-1 border-b px-2 active:cursor-grabbing">
      {renaming
        ? <Input autoFocus aria-label={`Rename lane ${lane.name}`} defaultValue={lane.name} className="h-7 text-sm"
          onBlur={event => rename(event.target.value)}
          onKeyDown={event => {
            if (event.key === "Enter") rename(event.currentTarget.value)
            else if (event.key === "Escape") setRenaming(false)
          }} />
        : <h3 className="min-w-0 truncate text-sm font-semibold" onDoubleClick={() => setRenaming(true)}>{lane.name}</h3>}
      {lane.done && <CheckIcon role="img" aria-label="Done lane" className="size-3.5 shrink-0 text-muted-foreground" />}
      <span className="shrink-0 text-xs tabular-nums text-muted-foreground" aria-label={`${cards.length} cards`}>{cards.length}</span>
      <span className="flex-1" />
      <ActionsMenu label={`Lane actions for ${lane.name}`} className={MENU_BUTTON} contentClassName="w-52">
        <DropdownMenuItem onSelect={() => setRenaming(true)}><PencilIcon />Rename</DropdownMenuItem>
        <DropdownMenuCheckboxItem inset checked={lane.done} onCheckedChange={done => actions.setLaneDone(lane.id, done)}>Done lane</DropdownMenuCheckboxItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem disabled={left === null} onSelect={() => { if (left) actions.moveLane(lane.id, left) }}><ArrowLeftIcon />Move left</DropdownMenuItem>
        <DropdownMenuItem disabled={right === null} onSelect={() => { if (right) actions.moveLane(lane.id, right) }}><ArrowRightIcon />Move right</DropdownMenuItem>
        <DropdownMenuItem onSelect={() => actions.addLane({ after: lane.id })}><PlusIcon />Add lane to the right…</DropdownMenuItem>
        <DropdownMenuItem disabled={cards.length === 0} onSelect={() => actions.selectLane(lane.id)}><ListChecksIcon />{SELECT_ALL_CARDS}</DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem variant="destructive" disabled={lanes.length === 1} onSelect={() => actions.deleteLane(lane)}><Trash2Icon />Delete lane…</DropdownMenuItem>
      </ActionsMenu>
    </header>
    <ul aria-label={`${lane.name} cards`} className="flex min-h-12 flex-1 flex-col gap-1.5 overflow-y-auto p-2"
      onDragOver={over} onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropAt(null) }} onDrop={drop}>
      {cards.map((card, index) => <CardItem key={card.id} card={card} lane={lane} lanes={lanes} previous={cardIds[index - 1] ?? null} next={cardIds[index + 1] ?? null}
        actions={actions} startDrag={startDrag} dropBefore={dropAt === index} working={card.sessions.some(link => working(link.session))}
        selected={selected.has(card.id)} selecting={selected.size > 0} />)}
      {dropAt === cards.length && <li aria-hidden className="h-0.5 shrink-0 rounded bg-primary" />}
    </ul>
    <AddCard lane={lane} create={title => actions.createCard(lane.id, title)} />
  </section>
})

type CardProps = {
  card: BoardCard
  lane: BoardLane
  lanes: BoardLane[]
  /** The card above, which Move up puts it before. */
  previous: string | null
  /** The card below, which Move down puts it after. */
  next: string | null
  actions: BoardActions
  startDrag: (event: DragEvent, item: Dragged) => void
  dropBefore: boolean
  /** Whether a linked session works now. */
  working: boolean
  selected: boolean
  /** Whether any card on the board is picked, which keeps every checkbox shown. */
  selecting: boolean
}

const CardItem = memo(function CardItem({ card, lane, lanes, previous, next, actions, startDrag, dropBefore, working, selected, selecting }: CardProps) {
  const archived = card.archivedAt !== null
  const click = (event: MouseEvent) => {
    const how = pickOf(event)
    if (how === "only") actions.openCard(card.id)
    else actions.pick(card.id, how)
  }
  return <>
    {dropBefore && <li aria-hidden className="h-0.5 shrink-0 rounded bg-primary" />}
    <li data-card-id={card.id} data-testid="board-card" data-selected={selected || undefined} draggable onDragStart={event => { event.stopPropagation(); startDrag(event, { kind: "card", id: card.id }) }}
      className={cn("group relative shrink-0 rounded-md border bg-background shadow-xs", archived && "opacity-60", selected && "border-primary ring-2 ring-primary/40")}>
      <button type="button" role="checkbox" aria-checked={selected} aria-label={`Select ${card.title}`}
        onClick={event => actions.pick(card.id, event.shiftKey ? "add" : "toggle")}
        className={cn(
          "absolute -top-1.5 -left-1.5 z-10 flex size-5 items-center justify-center rounded-full border bg-background shadow-xs outline-none transition-opacity after:absolute after:-inset-2 focus-visible:ring-3 focus-visible:ring-ring/50",
          selected ? "border-primary bg-primary text-primary-foreground" : "text-transparent hover:text-muted-foreground",
          selecting || selected ? "opacity-100" : "opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100",
        )}>
        <CheckIcon aria-hidden className="size-3" />
      </button>
      <button type="button" onClick={click}
        className="flex w-full flex-col gap-1.5 rounded-md p-2 pr-8 text-left outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
        <span className="text-sm break-words">{card.title}</span>
        {(card.labels.length > 0 || card.sessions.length > 0 || archived) && <span className="flex flex-wrap items-center gap-1">
          {card.labels.map(label => <LabelChip key={label} label={label} />)}
          {card.sessions.length > 0 && <span className="inline-flex items-center gap-0.5 text-xs text-muted-foreground" aria-label={`${card.sessions.length} linked sessions${working ? ", working" : ""}`}>
            <MessagesSquareIcon aria-hidden className={cn("size-3", working && "text-violet-600 dark:text-violet-400")} />{card.sessions.length}
          </span>}
          {archived && <span className="inline-flex items-center gap-0.5 text-xs text-muted-foreground"><ArchiveIcon aria-hidden className="size-3" />Archived</span>}
        </span>}
      </button>
      <ActionsMenu label={`Card actions for ${card.title}`} className={cn("absolute top-1.5 right-1.5", MENU_BUTTON)} contentClassName="w-56">
        <DropdownMenuItem onSelect={() => actions.openCard(card.id)}><SquareArrowOutUpRightIcon />Open</DropdownMenuItem>
        <DropdownMenuItem onSelect={() => actions.startSession(card, false)}><MessageSquarePlusIcon />{START_SESSION}</DropdownMenuItem>
        <DropdownMenuItem onSelect={() => actions.startSession(card, true)}><GitBranchPlusIcon />{START_IN_NEW_WORKTREE}</DropdownMenuItem>
        <DropdownMenuItem onSelect={() => actions.copyCard(card)}><ClipboardCopyIcon />Copy as Markdown</DropdownMenuItem>
        <DropdownMenuSub>
          <DropdownMenuSubTrigger><ArrowRightLeftIcon />Move to lane</DropdownMenuSubTrigger>
          <DropdownMenuPortal>
            <DropdownMenuSubContent>
              {lanes.map(other => <DropdownMenuItem key={other.id} disabled={other.id === lane.id} onSelect={() => actions.moveCard(card.id, other.id, {})}>{other.name}</DropdownMenuItem>)}
            </DropdownMenuSubContent>
          </DropdownMenuPortal>
        </DropdownMenuSub>
        <DropdownMenuItem disabled={previous === null} onSelect={() => { if (previous) actions.moveCard(card.id, lane.id, { before: previous }) }}><ArrowUpIcon />Move up</DropdownMenuItem>
        <DropdownMenuItem disabled={next === null} onSelect={() => { if (next) actions.moveCard(card.id, lane.id, { after: next }) }}><ArrowDownIcon />Move down</DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={() => actions.archiveCard(card, !archived)}>{archived ? <><ArchiveRestoreIcon />Unarchive</> : <><ArchiveIcon />Archive</>}</DropdownMenuItem>
        <DropdownMenuItem variant="destructive" onSelect={() => actions.deleteCard(card)}><Trash2Icon />Delete…</DropdownMenuItem>
      </ActionsMenu>
    </li>
  </>
})

export function LabelChip({ label, className }: { label: string; className?: string }) {
  return <span className={cn("inline-flex max-w-full items-center truncate rounded-full border px-1.5 text-xs leading-5", labelTone(label), className)}>{label}</span>
}

/** A button at the foot of a lane that turns into a title field: Enter adds the card and keeps the field for the next. */
function AddCard({ lane, create }: { lane: BoardLane; create: (title: string) => Promise<boolean> }) {
  const [adding, setAdding] = useState(false)
  const [title, setTitle] = useState("")
  const key = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Escape") { setAdding(false); setTitle("") }
    else if (event.key === "Enter" && !event.nativeEvent.isComposing && title.trim()) {
      event.preventDefault()
      void create(title.trim()).then(created => { if (created) setTitle("") })
    }
  }
  return <div className="shrink-0 p-2 pt-0">
    {adding
      ? <Input autoFocus aria-label={`New card in ${lane.name}`} placeholder="Card title, then Enter" value={title} className="h-8 text-sm"
        onChange={event => setTitle(event.target.value)} onKeyDown={key} onBlur={() => { if (!title.trim()) setAdding(false) }} />
      : <Button variant="ghost" size="sm" className="w-full justify-start text-muted-foreground" aria-label={`Add card to ${lane.name}`} onClick={() => setAdding(true)}><PlusIcon />Add card</Button>}
  </div>
}
