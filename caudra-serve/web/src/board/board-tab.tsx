import { Fragment, useMemo, useRef, useState, type DragEvent } from "react"
import { ArchiveIcon, ListFilterIcon, PlusIcon, TagIcon } from "lucide-react"

import type { TabId, WorktreeTab } from "@/center/model"
import { Button } from "@/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import {
  DropdownMenu, DropdownMenuCheckboxItem, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Input } from "@/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select"
import { useFocusReturn } from "@/hooks/use-focus-return"
import { nodeOf, type NodeId } from "@/lib/node"
import { WorkbenchDialog, type ActionDialog } from "@/workbench/dialogs"
import { HostedTab } from "@/workbench/hosted-tab"
import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/workbench/model"
import { boardApi, type Board, type BoardApi, type BoardLane } from "./api"
import { CardDialog } from "./card-dialog"
import { CARD_DRAG_TYPE, dropIndex, LANE_DRAG_TYPE, LaneColumn, type BoardActions, type Dragged } from "./lane"
import { boardLabels, dropPlace, filtering, movedCard, movedLane, NO_FILTER, shows, type BoardFilter } from "./model"
import { useBoard } from "./use-board"

type BoardTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "board" }> }

/** The personal board of the worktree's repository in a tab: lanes of cards, side by side. */
export default function BoardTab({ id, tab }: BoardTabProps) {
  return <HostedTab id={id} tab={tab}>{hosted => <BoardView client={hosted.client} node={nodeOf(tab)} />}</HostedTab>
}

function BoardView({ client, node }: { client: ReturnType<typeof workbenchClient>; node: NodeId }) {
  const api = useMemo(() => boardApi(client), [client])
  const { board, error, apply, change } = useBoard(api, node)
  const [filter, setFilter] = useState<BoardFilter>(NO_FILTER)
  const [opened, setOpened] = useState<string | null>(null)
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const [deleting, setDeleting] = useState<BoardLane | null>(null)
  const [laneDropAt, setLaneDropAt] = useState<number | null>(null)
  const dragged = useRef<Dragged | null>(null)
  if (board === null) return <p className="wb-empty">{error ?? "Loading board…"}</p>

  const laneIds = board.lanes.map(lane => lane.id)
  const held = (lane: string) => board.cards.filter(card => card.lane === lane).length
  const actions: BoardActions = {
    openCard: setOpened,
    moveCard: (card, lane, place) => void change(() => api.moveCard(card, lane, place), movedCard(board, card, lane, place)),
    archiveCard: (card, archived) => void change(() => api.updateCard(card.id, card.revision, { archived })),
    deleteCard: card => setDialog({
      title: "Delete card?", description: `Delete “${card.title}” from the board. This cannot be undone.`, action: "Delete Card", destructive: true,
      run: async () => { apply(await api.deleteCard(card.id)) },
    }),
    createCard: (lane, title) => change(() => api.createCard({ title, lane })),
    renameLane: (lane, name) => void change(() => api.updateLane(lane, { name })),
    setLaneDone: (lane, done) => void change(() => api.updateLane(lane, { done })),
    moveLane: (lane, place) => void change(() => api.moveLane(lane, place), movedLane(board, lane, place)),
    addLane: place => setDialog({
      title: "Add lane", description: "Cards move through lanes from left to right.", action: "Add Lane", initial: "", label: "Lane name",
      run: async name => { apply(await api.createLane(name, place)) },
    }),
    deleteLane: lane => held(lane.id) > 0 ? setDeleting(lane) : setDialog({
      title: `Delete lane ${lane.name}?`, description: "The lane holds no cards.", action: "Delete Lane", destructive: true,
      run: async () => { apply(await api.deleteLane(lane.id)) },
    }),
  }
  const startDrag = (event: DragEvent, item: Dragged) => {
    dragged.current = item
    event.dataTransfer.setData(item.kind === "card" ? CARD_DRAG_TYPE : LANE_DRAG_TYPE, item.id)
    event.dataTransfer.effectAllowed = "move"
  }
  const laneIndex = (event: DragEvent<HTMLDivElement>) =>
    dropIndex([...event.currentTarget.querySelectorAll(":scope > [data-lane-id]")], event.clientX, "x")
  const overLanes = (event: DragEvent<HTMLDivElement>) => {
    if (dragged.current?.kind !== "lane" || !event.dataTransfer.types.includes(LANE_DRAG_TYPE)) return
    event.preventDefault()
    event.dataTransfer.dropEffect = "move"
    setLaneDropAt(laneIndex(event))
  }
  const dropLane = (event: DragEvent<HTMLDivElement>) => {
    const item = dragged.current
    if (item?.kind !== "lane") return
    event.preventDefault()
    const place = dropPlace(laneIds, item.id, laneIndex(event))
    setLaneDropAt(null)
    if (place !== null) actions.moveLane(item.id, place)
  }
  const card = opened === null ? undefined : board.cards.find(item => item.id === opened)

  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <FilterBar board={board} filter={filter} setFilter={setFilter} />
    <div data-testid="board-lanes" className="flex min-h-0 flex-1 items-start gap-3 overflow-x-auto p-3"
      onDragOver={overLanes} onDrop={dropLane} onDragEnd={() => { dragged.current = null; setLaneDropAt(null) }}
      onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setLaneDropAt(null) }}>
      {board.lanes.map((lane, index) => <Fragment key={lane.id}>
        {laneDropAt === index && <div aria-hidden className="w-0.5 shrink-0 self-stretch rounded bg-primary" />}
        <LaneColumn lane={lane} lanes={board.lanes} cards={board.cards.filter(item => item.lane === lane.id && shows(filter, item))}
          actions={actions} dragged={() => dragged.current} startDrag={startDrag} />
      </Fragment>)}
      {laneDropAt === board.lanes.length && <div aria-hidden className="w-0.5 shrink-0 self-stretch rounded bg-primary" />}
      <Button variant="outline" className="shrink-0" onClick={() => actions.addLane({})}><PlusIcon />Add lane</Button>
    </div>
    {card && <CardDialog key={card.id} card={card} lanes={board.lanes} api={api} apply={apply}
      remove={removed => { setOpened(null); actions.deleteCard(removed) }} close={() => setOpened(null)} />}
    {dialog && <WorkbenchDialog key={dialog.title} action={dialog} close={() => setDialog(current => current === dialog ? null : current)} />}
    {deleting && <DeleteLaneDialog key={deleting.id} lane={deleting} lanes={board.lanes} cards={held(deleting.id)} api={api} apply={apply} close={() => setDeleting(null)} />}
  </div>
}

function FilterBar({ board, filter, setFilter }: { board: Board; filter: BoardFilter; setFilter: (filter: BoardFilter) => void }) {
  const labels = boardLabels(board.cards)
  const toggle = (label: string, picked: boolean) => setFilter({ ...filter, labels: picked ? [...filter.labels, label] : filter.labels.filter(other => other !== label) })
  return <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-1 border-b px-2 py-1">
    <div className="relative flex min-w-40 flex-1 items-center sm:max-w-80">
      <ListFilterIcon aria-hidden className="pointer-events-none absolute left-2 size-3.5 text-muted-foreground" />
      <Input aria-label="Filter cards" placeholder="Filter by title or description" value={filter.query} className="h-7 rounded-sm pl-7 text-[13px] md:text-[13px]"
        onChange={event => setFilter({ ...filter, query: event.target.value })}
        onKeyDown={event => { if (event.key === "Escape" && filter.query) { event.preventDefault(); setFilter({ ...filter, query: "" }) } }} />
    </div>
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="xs" className="rounded-sm" aria-label={filter.labels.length ? `Filter by label: ${filter.labels.join(", ")}` : "Filter by label"}>
          <TagIcon />{filter.labels.length ? `Labels (${filter.labels.length})` : "Labels"}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="max-h-80 w-52 overflow-y-auto">
        {labels.length === 0 ? <DropdownMenuItem disabled>No labels yet</DropdownMenuItem>
          : labels.map(label => <DropdownMenuCheckboxItem key={label} checked={filter.labels.includes(label)} onSelect={event => event.preventDefault()}
            onCheckedChange={picked => toggle(label, picked)}>{label}</DropdownMenuCheckboxItem>)}
      </DropdownMenuContent>
    </DropdownMenu>
    <Button variant="ghost" size="xs" className="rounded-sm aria-pressed:bg-accent" aria-pressed={filter.archived} onClick={() => setFilter({ ...filter, archived: !filter.archived })}>
      <ArchiveIcon />Show archived
    </Button>
    {filtering(filter) && <Button variant="ghost" size="xs" className="rounded-sm" onClick={() => setFilter(NO_FILTER)}>Clear filters</Button>}
  </div>
}

type DeleteLaneProps = { lane: BoardLane; lanes: BoardLane[]; cards: number; api: BoardApi; apply: (board: Board) => void; close: () => void }

/** Asks where the cards of a lane go before it is deleted. */
function DeleteLaneDialog({ lane, lanes, cards, api, apply, close }: DeleteLaneProps) {
  const others = lanes.filter(other => other.id !== lane.id)
  const [destination, setDestination] = useState(others[0]?.id ?? "")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const returnFocus = useFocusReturn(true)
  const remove = () => {
    if (busy) return
    setBusy(true)
    api.deleteLane(lane.id, destination).then(board => { apply(board); close() }, (failure: unknown) => setError(errorMessage(failure))).finally(() => setBusy(false))
  }
  return <Dialog open onOpenChange={open => { if (!open && !busy) close() }}>
    <DialogContent onCloseAutoFocus={returnFocus}>
      <form className="space-y-4" onSubmit={event => { event.preventDefault(); remove() }}>
        <DialogHeader>
          <DialogTitle>Delete lane {lane.name}?</DialogTitle>
          <DialogDescription>It holds {cards === 1 ? "1 card" : `${cards} cards`}. Choose the lane they move to.</DialogDescription>
        </DialogHeader>
        <Select value={destination} disabled={busy} onValueChange={setDestination}>
          <SelectTrigger aria-label="Move cards to" className="w-full"><SelectValue /></SelectTrigger>
          <SelectContent>{others.map(other => <SelectItem key={other.id} value={other.id}>{other.name}</SelectItem>)}</SelectContent>
        </Select>
        {error && <p role="alert" className="whitespace-pre-wrap break-words text-sm text-destructive">{error}</p>}
        <DialogFooter>
          <Button type="button" variant="outline" className="min-h-11 sm:min-h-9" disabled={busy} onClick={close}>Cancel</Button>
          <Button type="submit" variant="destructive" className="min-h-11 sm:min-h-9" disabled={busy || !destination}>{busy ? "Deleting…" : "Delete Lane"}</Button>
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>
}
