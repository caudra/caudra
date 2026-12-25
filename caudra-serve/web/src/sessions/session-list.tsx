import { CheckCheckIcon, SearchIcon, XIcon } from "lucide-react"
import { cn } from "cn"
import { Fragment, lazy, Suspense, useCallback, useLayoutEffect, useRef, useState, type DragEvent, type FormEvent, type KeyboardEvent, type ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import {
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
} from "#web/components/ui/sidebar"
import { useClock } from "#web/hooks/use-now"
import type { ListedSession, Segment, SessionMatch } from "@/sessions/api"
import { DELETE, DeleteSessionsDialog, HELD_IN_TERMINAL, useAnyHeldInTerminal } from "#web/sessions/delete-sessions"
import { heldInPlace, midnight, placeOf, recentGroups, shownOrder, type Place, type Section } from "@/sessions/organization"
import { picked, selectedLabel, SelectionContext, type Selection } from "#web/sessions/selection"
import {
  actionFailed,
  ARCHIVE,
  HoldInPlaceContext,
  PIN_DRAG_TYPE,
  SESSION_ROW,
  SessionRow,
} from "#web/sessions/session-row"
import { RECENT_SHELF, SHELF_CLOSED, SHELF_KEY, SHELF_OPEN } from "#web/sessions/shelves"
import { useOrganized } from "@/sessions/use-organized"
import { inScope } from "#web/home/model"
import { SpaceLine } from "#web/spaces/space-line"
import { pickedHome, pickedName, sessionPlace } from "@/spaces/place"
import { useApp } from "@/store"

const ArchivedRows = lazy(() => import("#web/sessions/archived"))

export const NO_SESSIONS = "No sessions yet."
export const SHOW_MORE = "Show more"
export const SEARCH_LABEL = "Search"
export const NEEDS_YOU = "Action required"
export const PINNED = "Pinned"
export const RECENT = "Recent"
export const WORKING = "Working"
export const DONE = "Done"
export const MARK_ALL_READ = "Mark all as read"
const ARCHIVED = "Archived"
export const SELECTION = "Selected sessions"
const CLEAR = "Clear"
const HEADING =
  "sticky top-0 z-1 -mx-2 flex items-center gap-1 bg-sidebar px-4 py-1 text-xs font-medium text-muted-foreground"
const SEARCHING = "Searching…"
export const INDEXING = "Indexing messages…"
const LISTING = "Listing sessions…"

export const noSessionsIn = (space: string) => `No sessions in ${space} yet.`

export function noMatches(words: string): string {
  return `No sessions match “${words}”.`
}

export function Note({ text, testId }: { text: string; testId?: string }) {
  return (
    <p className="px-2 text-xs text-muted-foreground" data-testid={testId}>
      {text}
    </p>
  )
}

export function SearchBox() {
  const searchSessions = useApp((state) => state.searchSessions)
  const clearSearch = useApp((state) => state.clearSearch)
  const searching = useApp((state) => state.search !== null)
  const [words, setWords] = useState("")
  const submit = (event: FormEvent) => {
    event.preventDefault()
    void searchSessions(words)
  }
  const clear = () => {
    setWords("")
    clearSearch()
  }
  return (
    <form role="search" className="relative flex items-center" onSubmit={submit}>
      <SearchIcon
        aria-hidden
        className="pointer-events-none absolute left-2 size-4 text-muted-foreground"
      />
      <Input
        value={words}
        onChange={(event) => setWords(event.target.value)}
        placeholder="Search sessions"
        aria-label="Search sessions"
        className="h-8 pr-8 pl-8 text-sm"
        data-testid="session-search"
      />
      {searching && (
        <button
          type="button"
          onClick={clear}
          aria-label="Clear the search"
          className="absolute right-2 text-muted-foreground hover:text-foreground"
          data-testid="clear-search"
        >
          <XIcon className="size-4" />
        </button>
      )}
    </form>
  )
}

export function Snippet({ segments }: { segments: Segment[] }) {
  return (
    <span className="line-clamp-2 text-xs text-muted-foreground" data-testid="snippet">
      {segments.map((segment, index) =>
        segment.matched ? (
          <mark key={index} className="rounded-sm bg-primary/15 text-foreground">
            {segment.text}
          </mark>
        ) : (
          <span key={index}>{segment.text}</span>
        )
      )}
    </span>
  )
}

function MatchRow({ match }: { match: SessionMatch }) {
  const open = useApp((state) => state.open)
  const active = useApp((state) => state.activeSessionId === match.id)
  const { space, place } = useApp(useShallow((state) => sessionPlace(state, match, state.space ?? pickedHome(state))))
  return (
    <SidebarMenuItem>
      <SidebarMenuButton
        isActive={active}
        onClick={() => open({ id: match.id, cwd: match.cwd, title: match.title, node: match.node })}
        className="h-auto flex-col items-start gap-0.5 py-1.5"
        data-testid="match"
        data-session-id={match.id}
      >
        <span className="w-full truncate">{match.title}</span>
        {space !== null && <SpaceLine space={space} rest={place} className="w-full text-xs text-muted-foreground" data-testid="match-place" />}
        <Snippet segments={match.snippet} />
      </SidebarMenuButton>
    </SidebarMenuItem>
  )
}

function Matches() {
  const search = useApp((state) => state.search)
  if (search === null) {
    return null
  }
  if (search.matches === null) {
    return <Note text={SEARCHING} />
  }
  if (search.error !== null) {
    return <Note text={search.error} testId="search-error" />
  }
  if (search.matches.length === 0) {
    return search.indexing ? (
      <Note text={INDEXING} testId="indexing" />
    ) : (
      <Note text={noMatches(search.words)} testId="no-matches" />
    )
  }
  return (
    <SidebarMenu data-testid="matches">
      {search.matches.map((match) => (
        <MatchRow key={match.id} match={match} />
      ))}
    </SidebarMenu>
  )
}

/** The next page of the list, in the same row. */
function ShowMore() {
  const showMore = useApp((state) => state.showMore)
  return (
    <SidebarMenuItem>
      <SidebarMenuButton size="sm" onClick={() => void showMore()} data-testid="show-more-sessions">
        <span className="text-muted-foreground">{SHOW_MORE}</span>
      </SidebarMenuButton>
    </SidebarMenuItem>
  )
}

function Rows({ items }: { items: ListedSession[] }) {
  return (
    <SidebarMenu>
      {items.map((row) => (
        <SessionRow key={row.id} session={row} />
      ))}
    </SidebarMenu>
  )
}

/** Recent's rows under a heading for each day group they span, when they span more than one. */
function RecentRows({ items }: { items: ListedSession[] }) {
  const groups = recentGroups(items, useClock(midnight))
  if (groups.length < 2) return <Rows items={items} />
  return groups.map((group) => (
    <Fragment key={group.rows[0]!.id}>
      <h4 className="px-2 pt-2 pb-0.5 text-xs text-muted-foreground/80" data-testid="recent-divider">
        {group.group}
      </h4>
      <Rows items={group.rows} />
    </Fragment>
  ))
}

function SectionHeading({ label, count }: { label: string; count?: number }) {
  return (
    <>
      {label} {count !== undefined && <span className="tabular-nums opacity-70">{count}</span>}
    </>
  )
}

/** A section that folds to its heading, and stays as the user left it until
 * `holdsOpen`, the open session when one of its rows shows it, changes. A
 * drop the section takes opens it. A `deferred` one renders its rows only while
 * open. `peek` shows under the heading while it is folded. */
function Shelf({
  name,
  label,
  count,
  holdsOpen = null,
  defaultOpen = true,
  deferred = false,
  peek,
  onDragOver,
  onDrop,
  children,
}: {
  name: Section
  label: string
  count?: number
  holdsOpen?: string | null
  defaultOpen?: boolean
  deferred?: boolean
  peek?: ReactNode
  onDragOver?: (event: DragEvent<HTMLElement>) => void
  onDrop?: (event: DragEvent<HTMLElement>) => void
  children: ReactNode
}) {
  const key = `${SHELF_KEY}${name}`
  const [open, setOpen] = useState(() => {
    const stored = localStorage.getItem(key)
    return stored === null ? defaultOpen : stored === SHELF_OPEN
  })
  const [held, setHeld] = useState<string | null>(null)
  if (holdsOpen !== held) {
    setHeld(holdsOpen)
    if (holdsOpen !== null) setOpen(true)
  }
  const details = (
    <details
      open={open}
      aria-label={label}
      data-section={name}
      onDragOver={onDragOver}
      onDrop={(event) => {
        onDrop?.(event)
        if (event.defaultPrevented) setOpen(true)
      }}
      onToggle={(event) => {
        const next = event.currentTarget.open
        setOpen(next)
        if (next === defaultOpen) localStorage.removeItem(key)
        else localStorage.setItem(key, next ? SHELF_OPEN : SHELF_CLOSED)
      }}
    >
      <summary className={cn(HEADING, "min-h-8 cursor-default pointer-coarse:min-h-11")}>
        <SectionHeading label={label} count={count} />
      </summary>
      {(open || !deferred) && children}
    </details>
  )
  if (peek === undefined) return details
  return (
    <div>
      {details}
      {!open && peek}
    </div>
  )
}

/** The open session when `rows` lists it, which holds their section open. */
function holding(rows: ListedSession[], activeId: string | null): string | null {
  return rows.some((row) => row.id === activeId) ? activeId : null
}

const NOTHING: ReadonlySet<string> = new Set()
const NONE_HELD: ReadonlyMap<string, Place> = new Map()
const NO_ROWS: ListedSession[] = []
const STEPS: Record<string, (at: number, last: number) => number> = {
  ArrowDown: (at, last) => Math.min(at + 1, last),
  ArrowUp: (at) => Math.max(at - 1, 0),
  Home: () => 0,
  End: (_at, last) => last,
}

/** The rows within `list` that no folded section hides, from the top down. */
function visibleRows(list: HTMLElement): HTMLElement[] {
  return [...list.querySelectorAll<HTMLElement>(SESSION_ROW)].filter((row) => row.closest("details:not([open])") === null)
}

/** Where the keyboard goes once the rows `leaving` leave `list`: the first
 * row shown after them that stays, else the last one before them. */
function rowAfter(list: HTMLElement, leaving: ReadonlySet<string>): HTMLElement | null {
  const rows = visibleRows(list)
  const stays = (row: HTMLElement) => !leaving.has(row.dataset.sessionId!)
  const last = rows.findLastIndex((row) => !stays(row))
  return rows.slice(last + 1).find(stays) ?? rows.slice(0, last).findLast(stays) ?? null
}

/** Moves the focus between the rows shown, when it is on one of them. */
function moveFocus(event: KeyboardEvent<HTMLElement>) {
  const step = Object.hasOwn(STEPS, event.key) ? STEPS[event.key] : undefined
  if (step === undefined || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
  const rows = visibleRows(event.currentTarget)
  const at = rows.findIndex((row) => row === document.activeElement)
  if (at < 0) return
  event.preventDefault()
  rows[step(at, rows.length - 1)]!.focus()
}

/** The listed sessions in their sections. Arrow keys move between the
 * rows, and rows picked with Shift or Mod archive together. A row whose
 * menu is open or whose title is edited keeps its place, so the menu or
 * the title stays under the user while its session starts or stops working. */
function OrganizedSessions() {
  const [places, setPlaces] = useState(NONE_HELD)
  const organized = heldInPlace(useOrganized(inScope), places)
  const shownNow = useRef(organized)
  useLayoutEffect(() => {
    shownNow.current = organized
  })
  const holdInPlace = useCallback((id: string) => {
    const place = placeOf(shownNow.current, id)
    if (place !== null) setPlaces((before) => new Map(before).set(id, place))
    return () =>
      setPlaces((before) => {
        const after = new Map(before)
        after.delete(id)
        return after
      })
  }, [])
  const reorder = useApp((state) => state.reorderPin)
  const archive = useApp((state) => state.archiveSessions)
  const seeSessions = useApp((state) => state.seeSessions)
  const activeId = useApp((state) => state.activeSessionId)
  const recentPeek = organized.recent.find((row) => row.id === activeId) ?? null
  const more = useApp((state) => state.nextCursor !== null)
  const [selected, setSelected] = useState(NOTHING)
  const anchor = useRef<string | null>(null)
  const list = useRef<HTMLDivElement>(null)
  const shown = shownOrder(organized)
  const chosen = selected.size === 0 ? NO_ROWS : shown.filter((row) => selected.has(row.id))
  const clear = () => {
    anchor.current = null
    setSelected(NOTHING)
  }
  const [deleting, setDeleting] = useState<ListedSession[] | null>(null)
  const held = useAnyHeldInTerminal(chosen)
  const selection: Selection = {
    selected,
    chosen,
    pick: (id, range) => {
      const order = visibleRows(list.current!).map((row) => row.dataset.sessionId!)
      setSelected(picked(selected, order, id, range ? anchor.current : null))
      if (!range) anchor.current = id
    },
    clear,
  }
  const showMore = more && (
    <SidebarMenu>
      <ShowMore />
    </SidebarMenu>
  )
  return (
    <SelectionContext.Provider value={selection}>
      <HoldInPlaceContext.Provider value={holdInPlace}>
        <div
          ref={list}
          data-testid="sessions"
          className="space-y-3"
          onKeyDown={(event) => {
            if (!event.currentTarget.contains(event.target as Node)) return
            if (event.key === "Escape") clear()
            else moveFocus(event)
          }}
        >
          {chosen.length > 0 && (
            <div
              role="toolbar"
              aria-label={SELECTION}
              className="sticky top-0 z-10 flex items-center gap-1 rounded-md bg-sidebar-accent px-2 py-1 text-xs"
              data-testid="selection"
            >
              <span className="flex-1">{selectedLabel(chosen.length)}</span>
              <Button
                size="sm"
                variant="ghost"
                className="h-6 text-xs"
                onClick={() => {
                  clear()
                  void archive(chosen).catch(actionFailed)
                }}
                data-testid="archive-selected"
              >
                {ARCHIVE}
              </Button>
              <span title={held ? HELD_IN_TERMINAL : undefined}>
                <Button
                  size="sm"
                  variant="ghost"
                  className="h-6 text-xs text-destructive"
                  disabled={held}
                  onClick={() => setDeleting(chosen)}
                  data-testid="delete-selected"
                >
                  {DELETE}
                </Button>
              </span>
              <Button size="sm" variant="ghost" className="h-6 text-xs" onClick={clear}>
                {CLEAR}
              </Button>
            </div>
          )}
          {deleting && <DeleteSessionsDialog rows={deleting} close={() => setDeleting(null)} />}
          {organized.needs.length > 0 && (
            <section aria-label={NEEDS_YOU} data-section="needs">
              <h3 className={HEADING}>
                <SectionHeading label={NEEDS_YOU} count={organized.needs.length} />
              </h3>
              <Rows items={organized.needs} />
            </section>
          )}
          {organized.pinned.length > 0 && (
            <Shelf
              name="pinned"
              label={PINNED}
              count={organized.pinned.length}
              holdsOpen={holding(organized.pinned, activeId)}
              onDragOver={(event) => {
                if (event.dataTransfer.types.includes(PIN_DRAG_TYPE)) event.preventDefault()
              }}
              onDrop={(event) => {
                const id = event.dataTransfer.getData(PIN_DRAG_TYPE)
                if (id) {
                  event.preventDefault()
                  void reorder(id, null).catch(actionFailed)
                }
              }}
            >
              <Rows items={organized.pinned} />
            </Shelf>
          )}
          {organized.working.length > 0 && (
            <Shelf name="working" label={WORKING} count={organized.working.length} holdsOpen={holding(organized.working, activeId)}>
              <Rows items={organized.working} />
            </Shelf>
          )}
          {organized.done.length > 0 && (
            <section aria-label={DONE} data-section="done">
              <h3 className={HEADING}>
                <SectionHeading label={DONE} count={organized.done.length} />
                <Button
                  size="xs"
                  variant="ghost"
                  className="-my-0.5 ml-auto font-normal text-muted-foreground pointer-coarse:h-11"
                  onClick={(event) => {
                    const ids = organized.done.map((row) => row.id)
                    const next = event.detail === 0 ? rowAfter(list.current!, new Set(ids)) : null
                    seeSessions(ids)
                    next?.focus()
                  }}
                  data-testid="mark-all-read"
                >
                  <CheckCheckIcon aria-hidden />
                  {MARK_ALL_READ}
                </Button>
              </h3>
              <Rows items={organized.done} />
            </section>
          )}
          {organized.recent.length > 0 ? (
            <Shelf
              name={RECENT_SHELF}
              label={RECENT}
              count={organized.recent.length}
              defaultOpen={false}
              peek={recentPeek && <Rows items={[recentPeek]} />}
            >
              <RecentRows items={organized.recent} />
              {showMore}
            </Shelf>
          ) : (
            showMore
          )}
        </div>
      </HoldInPlaceContext.Provider>
    </SelectionContext.Provider>
  )
}

function ArchivedSessions() {
  return (
    <div className="mt-3">
      <Shelf name="archived" label={ARCHIVED} defaultOpen={false} deferred>
        <Suspense fallback={<Note text="Loading archived sessions…" />}>
          <ArchivedRows />
        </Suspense>
      </Shelf>
    </div>
  )
}

/** The newest sessions of the picked scope, a page at a time, or what a
 * search found. A page can hold none of the scope's sessions and still
 * not be the last, so the list is empty only once no page is left. An empty
 * space still lists what waits on the user or works in the others. */
export function SessionList() {
  const listed = useApp((state) => state.listed)
  const scope = useApp((state) => state.group?.sessions ?? state.space ?? "all")
  const spacePicked = useApp((state) => state.space !== null)
  const space = useApp(pickedName)
  const searching = useApp((state) => state.search !== null)
  const listError = useApp((state) => state.listError)
  const more = useApp((state) => state.nextCursor !== null)
  const empty = listed?.length === 0 && !more
  return (
    <SidebarGroup>
      {searching && <SidebarGroupLabel>{SEARCH_LABEL}</SidebarGroupLabel>}
      <SidebarGroupContent>
        {searching ? (
          <Matches />
        ) : listError !== null ? (
          <Note text={listError} testId="list-error" />
        ) : listed === null ? (
          <Note text={LISTING} />
        ) : (
          <>
            {(!empty || spacePicked) && <OrganizedSessions />}
            {empty && (space === null ? <Note text={NO_SESSIONS} /> : <div className="mt-3"><Note text={noSessionsIn(space)} /></div>)}
          </>
        )}
        {!searching && <ArchivedSessions key={scope} />}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}
