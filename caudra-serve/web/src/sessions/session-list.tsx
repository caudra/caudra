import { SearchIcon, XIcon } from "lucide-react"
import { cn } from "cn"
import { lazy, Suspense, useEffect, useState, type FormEvent, type ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { Input } from "@/components/ui/input"
import {
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
} from "@/components/ui/sidebar"
import type { ListedSession, Segment, SessionMatch } from "@/sessions/api"
import { needsUser, pinOrder, section, sessionAttention, type Section } from "@/sessions/organization"
import { SessionRow, PIN_DRAG_TYPE, actionFailed } from "@/sessions/session-row"
import { useApp } from "@/store"

const ArchivedRows = lazy(() => import("@/sessions/archived"))

export const NO_SESSIONS = "No sessions yet."
export const SHOW_MORE = "Show more"
export const SEARCH_LABEL = "Search"
export const NEEDS_YOU = "Needs you"
export const PINNED = "Pinned"
export const RECENT = "Recent"
export const WORKING = "Working"
const ARCHIVED = "Archived"
const HEADING = "flex items-center gap-1 px-2 py-1 text-xs font-medium text-muted-foreground"
const SHELF_KEY = "caudra-sidebar-shelf-"
const SHELF_CLOSED = "closed"
const SEARCHING = "Searching…"
export const INDEXING = "Indexing messages…"
const LISTING = "Listing sessions…"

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

function SectionHeading({ label, count }: { label: string; count: number }) {
  return (
    <>
      {label} <span className="tabular-nums opacity-70">{count}</span>
    </>
  )
}

/** A section that folds to its heading, and stays as the user left it. */
function Shelf({
  name,
  label,
  count,
  children,
}: {
  name: Section
  label: string
  count: number
  children: ReactNode
}) {
  const key = `${SHELF_KEY}${name}`
  const [open, setOpen] = useState(() => localStorage.getItem(key) !== SHELF_CLOSED)
  return (
    <details
      open={open}
      aria-label={label}
      data-section={name}
      onToggle={(event) => {
        const next = event.currentTarget.open
        setOpen(next)
        if (next) localStorage.removeItem(key)
        else localStorage.setItem(key, SHELF_CLOSED)
      }}
    >
      <summary className={cn(HEADING, "min-h-8 cursor-default")}>
        <SectionHeading label={label} count={count} />
      </summary>
      {children}
    </details>
  )
}

/** The sessions that wait on the user and that `listed` leaves out, as
 * another project's: their rows where a list showed them, which is asked
 * for where none did. */
function useNeedingOutside(listed: ListedSession[]): ListedSession[] {
  const outside = useApp(
    useShallow((state) =>
      Object.keys(state.statuses).filter(
        (id) => needsUser(sessionAttention(state, id)) && !listed.some((row) => row.id === id)
      )
    )
  )
  const known = useApp((state) => state.known)
  const learn = useApp((state) => state.learnSessions)
  const unknown = outside.filter((id) => !Object.hasOwn(known, id)).join()
  useEffect(() => {
    if (unknown !== "") void learn(unknown.split(","))
  }, [unknown, learn])
  return outside.flatMap((id) => (Object.hasOwn(known, id) ? [known[id]!] : []))
}

/** What needs the user first, whatever row is picked, then pins in their
 * order, the rest newest first, and last the sessions that work and need
 * nobody. */
function OrganizedSessions({ listed }: { listed: ListedSession[] }) {
  const pills = useApp(
    useShallow((state) => Object.fromEntries(listed.map((row) => [row.id, sessionAttention(state, row.id)])))
  )
  const outside = useNeedingOutside(listed)
  const reorder = useApp((state) => state.reorderPin)
  const buckets: Record<Section, ListedSession[]> = {
    needs: [],
    pinned: [],
    recent: [],
    working: [],
    archived: [],
  }
  for (const row of listed) buckets[section(row, pills[row.id] ?? null)].push(row)
  buckets.needs.push(...outside.filter((row) => row.archivedAt == null))
  buckets.pinned.sort(pinOrder)
  return (
    <div data-testid="sessions" className="space-y-3">
      {buckets.needs.length > 0 && (
        <section aria-label={NEEDS_YOU} data-section="needs">
          <h3 className={HEADING}>
            <SectionHeading label={NEEDS_YOU} count={buckets.needs.length} />
          </h3>
          <Rows items={buckets.needs} />
        </section>
      )}
      {buckets.pinned.length > 0 && (
        <section
          aria-label={PINNED}
          data-section="pinned"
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
          <h3 className={HEADING}>{PINNED}</h3>
          <Rows items={buckets.pinned} />
        </section>
      )}
      {buckets.recent.length > 0 && (
        <section aria-label={RECENT} data-section="recent">
          <h3 className={HEADING}>{RECENT}</h3>
          <Rows items={buckets.recent} />
        </section>
      )}
      {buckets.working.length > 0 && (
        <Shelf name="working" label={WORKING} count={buckets.working.length}>
          <Rows items={buckets.working} />
        </Shelf>
      )}
    </div>
  )
}

function ArchivedSessions() {
  const [expanded, setExpanded] = useState(false)
  return (
    <details className="mt-3" onToggle={(event) => setExpanded(event.currentTarget.open)}>
      <summary className={cn(HEADING, "min-h-8 cursor-default")}>{ARCHIVED}</summary>
      {expanded && (
        <Suspense fallback={<Note text="Loading archived sessions…" />}>
          <ArchivedRows />
        </Suspense>
      )}
    </details>
  )
}

/** The newest sessions of the picked scope, a page at a time, or what a
 * search found. A page can hold none of the scope's sessions and still
 * not be the last, so the list is empty only once no page is left. */
export function SessionList() {
  const listed = useApp((state) => state.listed)
  const group = useApp((state) => state.group?.root ?? "all")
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
          <Note text={NO_SESSIONS} />
        ) : (
          <>
            <OrganizedSessions listed={listed} />
            {more && (
              <SidebarMenu>
                <ShowMore />
              </SidebarMenu>
            )}
          </>
        )}
        {!searching && <ArchivedSessions key={group} />}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}
