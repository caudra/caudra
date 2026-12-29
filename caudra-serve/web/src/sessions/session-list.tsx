import { CheckCheckIcon, SearchIcon, XIcon } from "lucide-react"
import { cn } from "cn"
import { createContext, lazy, Suspense, useCallback, useContext, useLayoutEffect, useRef, useState, type DragEvent, type FormEvent, type KeyboardEvent, type ReactNode } from "react"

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
import { heldInPlace, midnight, placeOf, recentGroups, shownOrder, type Organized, type Place, type Section } from "@/sessions/organization"
import { picked, selectedLabel, SelectionContext, type Selection } from "#web/sessions/selection"
import {
  actionFailed,
  ARCHIVE,
  HoldInPlaceContext,
  PIN_DRAG_TYPE,
  revealRow,
  rowAfter,
  SessionRow,
  visibleRows,
} from "#web/sessions/session-row"
import { RECENT_SHELF, SHELF_CLOSED, SHELF_KEY, SHELF_OPEN } from "#web/sessions/shelves"
import { useOrganized } from "@/sessions/use-organized"
import { SpaceLine } from "#web/spaces/space-line"
import { usePageShown } from "#web/spaces/space-pages"
import { pickedName, useListedPlace } from "@/spaces/place"
import { StoreContext, useApp, type AppState } from "@/store"

const ArchivedRows = lazy(() => import("#web/sessions/archived"))

export const NO_SESSIONS = "No sessions yet."
export const SHOW_MORE = "Show more"
export const SEARCH_LABEL = "Search"
export const PINNED = "Pinned"
export const RECENT = "Recent"
export const DONE = "Done"
export const MARK_ALL_READ = "Mark all as read"
const ARCHIVED = "Archived"
export const SELECTION = "Selected sessions"
const CLEAR = "Clear"
const HEADING =
  "sticky top-(--list-top,0px) z-1 -mx-2 flex items-center gap-1 bg-sidebar px-4 py-1 text-xs font-medium text-muted-foreground"
const SEARCHING = "Searching…"
export const INDEXING = "Indexing messages…"
const LISTING = "Listing sessions…"

export const noSessionsIn = (space: string) => `No sessions in ${space} yet.`

/** Tells the sessions of one scope, or what a search found there, from any others. */
const shownList = ({ space, group, search }: AppState): string => [space, group?.sessions, search?.words].join(" ")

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
  const searched = useApp((state) => state.search?.words)
  const [words, setWords] = useState(searched ?? "")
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
      {searched !== undefined && (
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
  const covered = usePageShown()
  const active = useApp((state) => state.activeSessionId === match.id && !covered)
  const { space, place } = useListedPlace(match)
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
    <div key={group.rows[0]!.id} className="isolate [--day-height:1.625rem]">
      <h4 className="sticky top-[calc(var(--list-top,0px)+var(--shelf-height))] z-1 -mx-2 h-(--day-height) bg-sidebar px-4 pt-2 text-xs text-muted-foreground/80" data-testid="recent-divider">
        {group.group}
      </h4>
      <Rows items={group.rows} />
    </div>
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
      <summary className={cn(HEADING, "min-h-(--shelf-height) cursor-default")}>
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
const OrganizedContext = createContext<Organized | null>(null)
const STEPS: Record<string, (at: number, last: number) => number> = {
  ArrowDown: (at, last) => Math.min(at + 1, last),
  ArrowUp: (at) => Math.max(at - 1, 0),
  Home: () => 0,
  End: (_at, last) => last,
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

/** The sessions the sidebar lists, by section. */
export const useSections = (): Organized => useContext(OrganizedContext)!

/** What scrolls in the sidebar, with every list of sessions in it. Arrow keys
 * move between their rows, and rows picked with Shift or Mod archive
 * together. A row whose menu is open or whose title is edited keeps its
 * place, so the menu or the title stays under the user while its session
 * starts or stops working.
 *
 * The sessions, the projects and the rail take turns as its `view`, below the
 * rows `above` and a `bar` that stays at the top. The same sessions come back
 * to where they were, or where one opened meanwhile shows. Other sessions, what
 * a search found and the projects start below the bar, which does not move. */
export function SidebarScroller({ className, view = "sessions", above, bar, children }: {
  className?: string
  view?: "sessions" | "projects" | "rail"
  above?: ReactNode
  bar?: ReactNode
  children: ReactNode
}) {
  const [places, setPlaces] = useState(NONE_HELD)
  const organized = heldInPlace(useOrganized(), places)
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
  const [selected, setSelected] = useState(NOTHING)
  const anchor = useRef<string | null>(null)
  const scroller = useRef<HTMLDivElement>(null)
  const content = useRef<HTMLDivElement>(null)
  const head = useRef<HTMLDivElement>(null)
  const sticky = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    const element = sticky.current
    if (element === null) return
    const measure = () => scroller.current!.style.setProperty("--list-top", `${element.offsetHeight}px`)
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [view])
  const store = useContext(StoreContext)!
  const shown = useApp(shownList)
  const top = useRef(0)
  const left = useRef<{ shown: string; active: string | null; top: number } | null>(null)
  useLayoutEffect(() => {
    if (view === "rail") return
    const list = scroller.current!
    const openNow = () => store.getState().activeSessionId
    const before = left.current
    const start = head.current!.offsetHeight
    const to = view === "sessions" && before?.shown === shown ? before.top : Math.min(top.current, start)
    // Even a short list has the room to stand there.
    content.current!.style.minHeight = `calc(100% + ${Math.min(to, start)}px)`
    list.scrollTop = top.current = to
    if (view === "projects") return
    const opened = before?.active !== openNow() && visibleRows(list).find((row) => row.dataset.sessionId === openNow())
    if (opened) revealRow(opened)
    return () => {
      left.current = { shown, active: openNow(), top: top.current }
    }
  }, [store, view, shown])
  const clear = () => {
    anchor.current = null
    setSelected(NOTHING)
  }
  const selection: Selection = {
    selected,
    chosen: selected.size === 0 ? NO_ROWS : shownOrder(organized).filter((row) => selected.has(row.id)),
    pick: (id, range) => {
      const order = visibleRows(scroller.current!).map((row) => row.dataset.sessionId!)
      setSelected(picked(selected, order, id, range ? anchor.current : null))
      if (!range) anchor.current = id
    },
    clear,
  }
  return (
    <OrganizedContext.Provider value={organized}>
      <SelectionContext.Provider value={selection}>
        <HoldInPlaceContext.Provider value={holdInPlace}>
          <div
            ref={scroller}
            className={cn("[--shelf-height:2rem] max-md:[--shelf-height:2.75rem] pointer-coarse:[--shelf-height:2.75rem]", className)}
            onScroll={(event) => {
              top.current = event.currentTarget.scrollTop
            }}
            onKeyDown={(event) => {
              if (!event.currentTarget.contains(event.target as Node)) return
              if (event.key === "Escape") clear()
              else moveFocus(event)
            }}
            data-testid="sidebar-scroller"
          >
            <div ref={content}>
              <div ref={head} hidden={view === "rail"}>{above}</div>
              {bar && <div ref={sticky} className="sticky top-0 z-2 border-t bg-sidebar">{bar}</div>}
              {children}
            </div>
          </div>
        </HoldInPlaceContext.Provider>
      </SelectionContext.Provider>
    </OrganizedContext.Provider>
  )
}

/** What to do with the rows picked together, while some are. */
export function SelectionBar() {
  const { chosen, clear } = useContext(SelectionContext)!
  const archive = useApp((state) => state.archiveSessions)
  const [deleting, setDeleting] = useState<ListedSession[] | null>(null)
  const held = useAnyHeldInTerminal(chosen)
  return (
    <>
      {chosen.length > 0 && (
        <div role="toolbar" aria-label={SELECTION} className="mx-2 mb-1 flex items-center gap-1 rounded-md bg-sidebar-accent px-2 py-1 text-xs" data-testid="selection">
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
    </>
  )
}

/** The pins, what finished unseen and the rest, each in its section. */
function OrganizedSessions() {
  const { pinned, done, recent } = useSections()
  const reorder = useApp((state) => state.reorderPin)
  const seeSessions = useApp((state) => state.seeSessions)
  const activeId = useApp((state) => state.activeSessionId)
  const recentPeek = recent.find((row) => row.id === activeId) ?? null
  const more = useApp((state) => state.nextCursor !== null)
  const showMore = more && (
    <SidebarMenu>
      <ShowMore />
    </SidebarMenu>
  )
  return (
    <div data-testid="sessions" className="space-y-3">
      {pinned.length > 0 && (
        <Shelf
          name="pinned"
          label={PINNED}
          count={pinned.length}
          holdsOpen={holding(pinned, activeId)}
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
          <Rows items={pinned} />
        </Shelf>
      )}
      {done.length > 0 && (
        <section aria-label={DONE} data-section="done">
          <h3 className={HEADING}>
            <SectionHeading label={DONE} count={done.length} />
            <Button
              size="xs"
              variant="ghost"
              className="-my-0.5 ml-auto font-normal text-muted-foreground pointer-coarse:h-11"
              onClick={(event) => {
                const ids = done.map((row) => row.id)
                const next = event.detail === 0 ? rowAfter(event.currentTarget, new Set(ids)) : null
                seeSessions(ids)
                next?.focus()
              }}
              data-testid="mark-all-read"
            >
              <CheckCheckIcon aria-hidden />
              {MARK_ALL_READ}
            </Button>
          </h3>
          <Rows items={done} />
        </section>
      )}
      {recent.length > 0 ? (
        <Shelf
          name={RECENT_SHELF}
          label={RECENT}
          count={recent.length}
          peek={recentPeek && <Rows items={[recentPeek]} />}
        >
          <RecentRows items={recent} />
          {showMore}
        </Shelf>
      ) : (
        showMore
      )}
    </div>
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
 * not be the last, so the list is empty only once no page is left. */
export function SessionList() {
  const listed = useApp((state) => state.listed)
  const shown = useApp(shownList)
  const space = useApp(pickedName)
  const searching = useApp((state) => state.search !== null)
  const listError = useApp((state) => state.listError)
  const more = useApp((state) => state.nextCursor !== null)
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
        ) : listed.length === 0 && !more ? (
          <Note text={space === null ? NO_SESSIONS : noSessionsIn(space)} />
        ) : (
          <OrganizedSessions />
        )}
        {!searching && (
          <SelectionContext.Provider value={null}>
            <ArchivedSessions key={shown} />
          </SelectionContext.Provider>
        )}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}
