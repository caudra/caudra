import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type DragEvent, type KeyboardEvent } from "react"
import { useShallow } from "zustand/react/shallow"
import { cn } from "cn"
import { ActivityIcon, ArchiveIcon, ClipboardCopyIcon, DownloadIcon, FileDownIcon, FolderGitIcon, ListFilterIcon, MessagesSquareIcon, PlusIcon, TagIcon } from "lucide-react"

import { UNTITLED } from "@/sessions/send-to"
import type { TabId, WorktreeTab } from "@/center/model"
import { FilterDisclosure, FilterGroup } from "#web/components/surfaces/filter-disclosure"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import {
  DropdownMenu, DropdownMenuCheckboxItem, DropdownMenuContent, DropdownMenuItem, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { copy } from "#web/lib/clipboard"
import { nodeOf } from "@/lib/node"
import { downloadBlob } from "#web/media/client"
import { worktreeName, type Worktree } from "@/projects/api"
import { usePanel } from "#web/router"
import { projectsOf, useApp } from "@/store"
import { WorkbenchDialog, type ActionDialog } from "#web/workbench/dialogs"
import { NO_SELECTION, pick, type Selection } from "#web/workbench/selection"
import type { HostedWorkbench } from "#web/workbench/editors"
import { HostedTab } from "#web/workbench/hosted-tab"
import { errorMessage } from "@/lib/error-message"
import { useOpenInTab } from "#web/workbench/open"
import { worktreeRefOf } from "#web/workbench/use-worktree"
import { boardApi, type Board, type BoardApi, type BoardCard, type BoardLane, type BulkAction } from "@/board/api"
import { BulkBar } from "./bulk-bar"
import { CardDialog } from "./card-dialog"
import { CARD_DRAG_TYPE, dropIndex, LANE_DRAG_TYPE, LaneColumn, type BoardActions, type Dragged } from "./lane"
import { boardMarkdown, cardMarkdown, COPIED_BOARD, COPIED_CARD, COPY_SOURCE } from "./markdown"
import { activityOf, boardLabels, boardRepositories, boardSessions, bulkChanged, checkoutNameAt, dropPlace, movedCard, movedLane, NO_FILTER, shows, type BoardFilter } from "./model"
import { launchDraft } from "@/board/launch"
import { useBoard } from "./use-board"

const MARKDOWN_TYPE = "text/markdown;charset=utf-8"
const NO_SESSIONS: string[] = []
const NO_CARDS: BoardCard[] = []
/** Actions after which the cards picked are gone from view, so the selection ends. */
const ENDS_SELECTION: ReadonlySet<BulkAction["action"]> = new Set(["delete", "archive"])
const CRITERION_CLASS = "max-w-full rounded-sm pointer-coarse:min-h-11 aria-pressed:border-primary aria-pressed:bg-accent aria-pressed:text-accent-foreground"
export const FILTER_CARDS = "Filter cards"
export const FILTER_BY_LABEL = "Filter by label"
export const FILTER_BY_SESSION = "Filter by session"
export const WORKING_NOW = "Working now"
export const SHOW_ARCHIVED = "Show archived"
export const EXPORT = "Export"

type BoardTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "board" }> }

/** The personal board of the worktree's repository in a tab: lanes of cards, side by side. */
export default function BoardTab({ id, tab }: BoardTabProps) {
  return <HostedTab id={id} tab={tab}>{hosted => <BoardView id={id} hosted={hosted} />}</HostedTab>
}

/** Whether a session linked to a card of `board` works or waits on the reader now. Only a
 * change among the linked sessions renders the board again. */
function useWorking(board: Board | null): (session: string) => boolean {
  const linked = useMemo(() => board === null ? NO_SESSIONS : [...new Set(board.cards.flatMap(card => card.sessions.map(link => link.session)))], [board])
  const busy = useApp(useShallow(state => linked.filter(session => {
    const activity = activityOf(state.statuses[session])
    return activity === "working" || activity === "waiting"
  })))
  return useMemo(() => {
    const ids = new Set(busy)
    return session => ids.has(session)
  }, [busy])
}

function BoardView({ id, hosted: { client, worktree } }: { id: TabId; hosted: HostedWorkbench }) {
  const api = useMemo(() => boardApi(client), [client])
  const { board, error, apply, change } = useBoard(api, nodeOf(worktree))
  const requested = useApp(state => state.boardCardRequests[id])
  const tookCard = useApp(state => state.tookBoardCard)
  const launchFromCard = useApp(state => state.launchFromCard)
  const working = useWorking(board)
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  const [filter, setFilter] = useState<BoardFilter>(NO_FILTER)
  const [opened, setOpened] = useState<string | null>(null)
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const [deleting, setDeleting] = useState<BoardLane | null>(null)
  const [laneDropAt, setLaneDropAt] = useState<number | null>(null)
  const [selection, setSelection] = useState<Selection>(NO_SELECTION)
  const dragged = useRef<Dragged | null>(null)
  const loaded = board !== null
  useEffect(() => {
    if (requested === undefined || !loaded) return
    setOpened(requested)
    tookCard(id)
  }, [requested, loaded, tookCard, id])
  const shownCards = useMemo(() => new Map(board?.lanes.map(lane => [lane.id, board.cards.filter(item => item.lane === lane.id && shows(filter, item, working))])), [board, filter, working])
  const shown = useMemo(() => board?.lanes.flatMap(lane => shownCards.get(lane.id) ?? []) ?? NO_CARDS, [board, shownCards])
  const chosen = useMemo(() => selection.paths.size === 0 ? NO_CARDS : shown.filter(card => selection.paths.has(card.id)), [selection, shown])
  const clearSelection = useCallback(() => setSelection(NO_SELECTION), [])
  const actions = useMemo<BoardActions | null>(() => {
    if (board === null) return null
    const held = (lane: string) => board.cards.some(card => card.lane === lane)
    return {
      openCard: setOpened,
      startSession: (card, fresh) => {
        setOpened(null)
        launchFromCard({ origin: { worktree: worktreeRefOf(worktree), card: card.id }, title: card.title, text: launchDraft([card], board.lanes), fresh }, worktree.root)
        if (phone) setPanel("chat")
      },
      copyCard: card => copy(cardMarkdown(card, board.lanes), COPIED_CARD, true, COPY_SOURCE),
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
      deleteLane: lane => held(lane.id) ? setDeleting(lane) : setDialog({
        title: `Delete lane ${lane.name}?`, description: "The lane holds no cards.", action: "Delete Lane", destructive: true,
        run: async () => { apply(await api.deleteLane(lane.id)) },
      }),
      pick: (card, how) => setSelection(current => pick(current, shown.map(item => item.id), card, how)),
      selectLane: lane => setSelection(current => ({
        paths: new Set([...current.paths, ...(shownCards.get(lane) ?? []).map(card => card.id)]),
        anchor: current.anchor,
      })),
    }
  }, [board, api, apply, change, launchFromCard, phone, setPanel, worktree, shown, shownCards])
  const changeCards = useCallback(async (action: BulkAction) => {
    if (board === null || chosen.length === 0) return
    const ids = chosen.map(card => card.id)
    if (ENDS_SELECTION.has(action.action)) clearSelection()
    await change(() => api.bulk(ids, action), bulkChanged(board, ids, action))
  }, [board, chosen, api, change, clearSelection])
  const startDrag = useCallback((event: DragEvent, item: Dragged) => {
    dragged.current = item
    event.dataTransfer.setData(item.kind === "card" ? CARD_DRAG_TYPE : LANE_DRAG_TYPE, item.id)
    event.dataTransfer.effectAllowed = "move"
  }, [])
  const draggedNow = useCallback(() => dragged.current, [])
  if (board === null || actions === null) return <p className="wb-empty">{error ?? "Loading board…"}</p>

  const laneIds = board.lanes.map(lane => lane.id)
  const held = (lane: string) => board.cards.filter(card => card.lane === lane).length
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
  const selectionKeys = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.defaultPrevented || event.nativeEvent.isComposing || !event.currentTarget.contains(event.target as Node) || typing(event.target)) return
    if (event.key === "Escape" && selection.paths.size > 0) {
      event.preventDefault()
      clearSelection()
    } else if (event.key.toLowerCase() === "a" && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && shown.length > 0) {
      event.preventDefault()
      setSelection({ paths: new Set(shown.map(item => item.id)), anchor: null })
    }
  }

  return <div className="relative flex min-h-0 min-w-0 flex-1 flex-col" onKeyDown={selectionKeys}>
    <FilterBar board={board} tree={worktree} filter={filter} setFilter={setFilter} working={working} />
    <div data-testid="board-lanes" className={cn("flex min-h-0 flex-1 items-start gap-3 overflow-x-auto p-3", chosen.length > 0 && "pb-16")}
      onDragOver={overLanes} onDrop={dropLane} onDragEnd={() => { dragged.current = null; setLaneDropAt(null) }}
      onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setLaneDropAt(null) }}>
      {board.lanes.map((lane, index) => <Fragment key={lane.id}>
        {laneDropAt === index && <div aria-hidden className="w-0.5 shrink-0 self-stretch rounded bg-primary" />}
        <LaneColumn lane={lane} lanes={board.lanes} cards={shownCards.get(lane.id)!}
          actions={actions} dragged={draggedNow} startDrag={startDrag} working={working} selected={selection.paths} />
      </Fragment>)}
      {laneDropAt === board.lanes.length && <div aria-hidden className="w-0.5 shrink-0 self-stretch rounded bg-primary" />}
      <Button variant="outline" className="shrink-0" onClick={() => actions.addLane({})}><PlusIcon />Add lane</Button>
    </div>
    {chosen.length > 0 && <BulkBar cards={chosen} lanes={board.lanes} labels={boardLabels(board.cards)} compact={phone}
      act={changeCards} ask={setDialog} clear={clearSelection} />}
    {card && <CardDialog key={card.id} card={card} board={board} api={api} client={client} tree={worktree} apply={apply}
      remove={removed => { setOpened(null); actions.deleteCard(removed) }} start={actions.startSession} close={() => setOpened(null)} />}
    {dialog && <WorkbenchDialog key={dialog.title} action={dialog} close={() => setDialog(current => current === dialog ? null : current)} />}
    {deleting && <DeleteLaneDialog key={deleting.id} lane={deleting} lanes={board.lanes} cards={held(deleting.id)} api={api} apply={apply} close={() => setDeleting(null)} />}
  </div>
}

/** Whether keys pressed at `target` type text, which the board's own keys leave alone. */
function typing(target: EventTarget): boolean {
  return target instanceof HTMLElement && (target.isContentEditable || target.matches("input, textarea, select"))
}

type FilterBarProps = { board: Board; tree: Worktree; filter: BoardFilter; setFilter: (filter: BoardFilter) => void; working: (session: string) => boolean }

/** How many of the criteria behind the Filters button are on; the search beside it counts apart. */
export function criteriaOn(filter: BoardFilter): number {
  return filter.labels.length + Number(filter.session !== null) + Number(filter.working) + Number(filter.archived)
}

/** The board's toolbar: the repository and the search stay shown, the rest of the criteria sit behind Filters. */
export function FilterBar({ board, tree, filter, setFilter, working }: FilterBarProps) {
  const labels = boardLabels(board.cards)
  const toggle = (label: string) => setFilter({ ...filter, labels: filter.labels.includes(label) ? filter.labels.filter(other => other !== label) : [...filter.labels, label] })
  return <div data-testid="board-toolbar" className="@container flex min-h-9 shrink-0 items-center gap-1 border-b px-2 py-1">
    <RepositoryPicker tree={tree} />
    <div className="relative flex min-w-0 flex-1 items-center sm:max-w-80">
      <ListFilterIcon aria-hidden className="pointer-events-none absolute left-2 size-3.5 text-muted-foreground" />
      <Input aria-label={FILTER_CARDS} placeholder={FILTER_CARDS} value={filter.query} className="h-7 rounded-sm pl-7 text-[13px] md:text-[13px]"
        onChange={event => setFilter({ ...filter, query: event.target.value })}
        onKeyDown={event => { if (event.key === "Escape" && filter.query) { event.preventDefault(); setFilter({ ...filter, query: "" }) } }} />
    </div>
    <FilterDisclosure active={criteriaOn(filter)} onReset={() => setFilter({ ...NO_FILTER, query: filter.query })} testId="board-filters">
      <FilterGroup title="Labels">
        {labels.length === 0 ? <p className="text-xs text-muted-foreground">No labels yet</p>
          : <div role="group" aria-label={filter.labels.length ? `${FILTER_BY_LABEL}: ${filter.labels.join(", ")}` : FILTER_BY_LABEL} className="flex max-h-40 flex-wrap gap-1 overflow-y-auto">
            {labels.map(label => <Button key={label} variant="outline" size="xs" className={CRITERION_CLASS} aria-pressed={filter.labels.includes(label)} onClick={() => toggle(label)}>
              <TagIcon /><span className="truncate">{label}</span>
            </Button>)}
          </div>}
      </FilterGroup>
      <FilterGroup title="Session">
        <SessionFilter board={board} tree={tree} filter={filter} setFilter={setFilter} />
      </FilterGroup>
      <FilterGroup title="Status">
        <div className="flex flex-wrap gap-1">
          <Button variant="outline" size="xs" className={CRITERION_CLASS} aria-pressed={filter.working} onClick={() => setFilter({ ...filter, working: !filter.working })}>
            <ActivityIcon />{WORKING_NOW}
          </Button>
          <Button variant="outline" size="xs" className={CRITERION_CLASS} aria-pressed={filter.archived} onClick={() => setFilter({ ...filter, archived: !filter.archived })}>
            <ArchiveIcon />{SHOW_ARCHIVED}
          </Button>
        </div>
      </FilterGroup>
    </FilterDisclosure>
    <ExportMenu board={board} tree={tree} filter={filter} working={working} />
  </div>
}

/** The repositories whose boards `tree`'s machine shows, the one `tree` checks out, and its name. */
function useBoardRepositories(tree: Worktree) {
  const projects = useApp(state => projectsOf(state, nodeOf(tree)))
  const { repositories, current } = boardRepositories(projects ?? [], tree)
  return { repositories, current, name: current?.project.name ?? worktreeName(tree) }
}

/** Copies or downloads the cards the filter shows as Markdown. */
function ExportMenu({ board, tree, filter, working }: { board: Board; tree: Worktree; filter: BoardFilter; working: (session: string) => boolean }) {
  const { name } = useBoardRepositories(tree)
  const markdown = () => boardMarkdown(board, name, filter, working)
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <Button variant="ghost" size="icon-xs" className="shrink-0 rounded-sm pointer-coarse:size-11" aria-label={EXPORT} title={EXPORT}><FileDownIcon /></Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-52">
      <DropdownMenuItem onSelect={() => copy(markdown(), COPIED_BOARD, true, COPY_SOURCE)}><ClipboardCopyIcon />Copy as Markdown</DropdownMenuItem>
      <DropdownMenuItem onSelect={() => downloadBlob(new Blob([markdown()], { type: MARKDOWN_TYPE }), `${name}-board.md`)}><DownloadIcon />Download as Markdown</DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>
}

/** Shows the board of another repository on the same machine, in its own tab. */
function RepositoryPicker({ tree }: { tree: Worktree }) {
  const openInTab = useOpenInTab()
  const { repositories, current, name } = useBoardRepositories(tree)
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <Button variant="ghost" size="xs" className="min-w-0 max-w-48 shrink rounded-sm pointer-coarse:min-h-11" aria-label={`Repository: ${name}`}>
        <FolderGitIcon /><span className="hidden truncate @md:inline">{name}</span>
      </Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="start" className="max-h-80 w-64 overflow-y-auto">
      <DropdownMenuRadioGroup value={current?.main.id ?? ""} onValueChange={id => {
        const picked = repositories.find(({ main }) => main.id === id)
        if (picked !== undefined) openInTab.board(worktreeRefOf(picked.main))
      }}>
        {repositories.map(({ project, main }) => <DropdownMenuRadioItem key={main.id} value={main.id} title={project.root}>
          <span className="truncate">{project.name}</span>
        </DropdownMenuRadioItem>)}
      </DropdownMenuRadioGroup>
    </DropdownMenuContent>
  </DropdownMenu>
}

/** Picks the session whose cards the board shows, among those linked to any
 * card, each named with the checkout it works in. */
function SessionFilter({ board, tree, filter, setFilter }: { board: Board; tree: Worktree; filter: BoardFilter; setFilter: (filter: BoardFilter) => void }) {
  const projects = useApp(state => projectsOf(state, nodeOf(tree)))
  const sessions = boardSessions(board.cards)
  const picked = sessions.find(link => link.session === filter.session)
  const label = picked ? picked.title || UNTITLED : null
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <Button variant="outline" size="xs" className="w-full justify-start rounded-sm pointer-coarse:min-h-11" aria-label={label ? `${FILTER_BY_SESSION}: ${label}` : FILTER_BY_SESSION}>
        <MessagesSquareIcon /><span className="truncate">{label ?? "Any session"}</span>
      </Button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="start" className="max-h-80 w-64 overflow-y-auto">
      {sessions.length === 0 ? <DropdownMenuItem disabled>No linked sessions yet</DropdownMenuItem>
        : sessions.map(link => <DropdownMenuCheckboxItem key={link.session} checked={filter.session === link.session}
          onCheckedChange={checked => setFilter({ ...filter, session: checked ? link.session : null })}>
          <SessionName title={link.title || UNTITLED} checkout={checkoutNameAt(link.cwd, projects ?? [])} />
        </DropdownMenuCheckboxItem>)}
    </DropdownMenuContent>
  </DropdownMenu>
}

function SessionName({ title, checkout }: { title: string; checkout: string | null }) {
  return <span className="flex min-w-0 flex-col">
    <span className="truncate">{title}</span>
    {checkout && <span className="truncate text-xs text-muted-foreground">{checkout}</span>}
  </span>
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
      <DialogForm onSubmit={event => { event.preventDefault(); remove() }}>
        <DialogHeader>
          <DialogTitle>Delete lane {lane.name}?</DialogTitle>
          <DialogDescription>It holds {cards === 1 ? "1 card" : `${cards} cards`}. Choose the lane they move to.</DialogDescription>
        </DialogHeader>
        <DialogBody className="space-y-4">
          <Select value={destination} disabled={busy} onValueChange={setDestination}>
            <SelectTrigger aria-label="Move cards to" className="w-full"><SelectValue /></SelectTrigger>
            <SelectContent>{others.map(other => <SelectItem key={other.id} value={other.id}>{other.name}</SelectItem>)}</SelectContent>
          </Select>
          {error && <p role="alert" className="whitespace-pre-wrap break-words text-sm text-destructive">{error}</p>}
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="outline" className="min-h-11 sm:min-h-9" disabled={busy} onClick={close}>Cancel</Button>
          <Button type="submit" variant="destructive" className="min-h-11 sm:min-h-9" disabled={busy || !destination}>{busy ? "Deleting…" : "Delete Lane"}</Button>
        </DialogFooter>
      </DialogForm>
    </DialogContent>
  </Dialog>
}
