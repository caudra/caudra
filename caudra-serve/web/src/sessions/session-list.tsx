import { RefreshCwIcon, SearchIcon, XIcon } from "lucide-react"
import { lazy, Suspense, useState, type FormEvent } from "react"

import { Input } from "@/components/ui/input"
import {
  SidebarGroup,
  SidebarGroupAction,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
} from "@/components/ui/sidebar"
import type { ListedSession, Segment, SessionMatch } from "@/sessions/api"
import { attention, pinOrder, recentGroups, section, type Section } from "@/sessions/organization"
import { SessionRow, PIN_DRAG_TYPE, actionFailed } from "@/sessions/session-row"
import { useApp } from "@/store"

export { IN_A_TERMINAL } from "@/status/session-status"
const ArchivedRows = lazy(() => import("@/sessions/archived"))

export const NO_SESSIONS = "No sessions yet."
export const SHOW_MORE = "Show more"
export const SEARCH_LABEL = "Search"
export const SESSIONS_LABEL = "Sessions"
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

function OrganizedSessions({
  listed,
  showProject,
}: {
  listed: ListedSession[]
  showProject: boolean
}) {
  const statuses = useApp((state) => state.statuses)
  const sessions = useApp((state) => state.sessions)
  const unseen = useApp((state) => state.unseenSessions)
  const projects = useApp((state) => state.projectTree)
  const reorder = useApp((state) => state.reorderPin)
  const buckets: Record<Section, ListedSession[]> = {
    needs: [],
    working: [],
    pinned: [],
    recent: [],
    archived: [],
  }
  for (const row of listed)
    buckets[
      section(
        row,
        attention(
          Object.hasOwn(statuses, row.id) ? statuses[row.id] : undefined,
          Object.hasOwn(sessions, row.id) ? sessions[row.id] : undefined,
          unseen[row.id] === true
        )
      )
    ].push(row)
  buckets.pinned.sort(pinOrder)
  const rows = (items: ListedSession[]) => (
    <SidebarMenu>
      {items.map((row) => (
        <SessionRow key={row.id} session={row} showProject={showProject} />
      ))}
    </SidebarMenu>
  )
  return (
    <div data-testid="sessions" className="space-y-3">
      {(
        [
          ["needs", "Needs you"],
          ["working", "Working"],
          ["pinned", "Pinned"],
        ] as const
      ).map(
        ([key, label]) =>
          buckets[key].length > 0 && (
            <section
              key={key}
              aria-label={label}
              data-section={key}
              onDragOver={(event) => {
                if (key === "pinned" && event.dataTransfer.types.includes(PIN_DRAG_TYPE))
                  event.preventDefault()
              }}
              onDrop={(event) => {
                const id = event.dataTransfer.getData(PIN_DRAG_TYPE)
                if (key === "pinned" && id) {
                  event.preventDefault()
                  void reorder(id, null).catch(actionFailed)
                }
              }}
            >
              <h3 className="px-2 py-1 text-xs font-medium text-muted-foreground">
                {label} <span className="tabular-nums">{buckets[key].length}</span>
              </h3>
              {rows(buckets[key])}
            </section>
          )
      )}
      {buckets.recent.length > 0 && (
        <section aria-label="Recent" data-section="recent">
          <h3 className="px-2 py-1 text-xs font-medium text-muted-foreground">Recent</h3>
          {showProject
            ? recentGroups(buckets.recent, projects ?? []).map((group) => (
                <details key={group.root} open className="group" data-testid="session-group">
                  <summary
                    className="min-h-9 cursor-pointer truncate px-2 py-2 text-xs text-muted-foreground"
                    title={group.root}
                  >
                    {group.label} <span className="tabular-nums">{group.rows.length}</span>
                  </summary>
                  {rows(group.rows)}
                </details>
              ))
            : rows(buckets.recent)}
        </section>
      )}
    </div>
  )
}

function ArchivedSessions() {
  const [expanded, setExpanded] = useState(false)
  return (
    <details className="mt-3" onToggle={(event) => setExpanded(event.currentTarget.open)}>
      <summary className="min-h-11 cursor-pointer px-2 py-3 text-xs font-medium text-muted-foreground">
        Archived
      </summary>
      {expanded && (
        <Suspense fallback={<Note text="Loading archived sessions…" />}>
          <ArchivedRows />
        </Suspense>
      )}
    </details>
  )
}

/** The newest sessions of the picked row, a page at a time, or what a
 * search found. A page can hold none of the project's sessions and still
 * not be the last, so the list is empty only once no page is left. */
export function SessionList() {
  const listed = useApp((state) => state.listed)
  const allProjects = useApp((state) => state.group === null)
  const group = useApp((state) => state.group?.root ?? "all")
  const searching = useApp((state) => state.search !== null)
  const listError = useApp((state) => state.listError)
  const more = useApp((state) => state.nextCursor !== null)
  const refreshSessions = useApp((state) => state.refreshSessions)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const refresh = () => {
    void refreshSessions()
    void refreshProjects()
  }
  return (
    <SidebarGroup>
      <SidebarGroupLabel>{searching ? SEARCH_LABEL : SESSIONS_LABEL}</SidebarGroupLabel>
      <SidebarGroupAction title="Refresh the list" onClick={refresh} data-testid="refresh-sessions">
        <RefreshCwIcon />
        <span className="sr-only">Refresh the list</span>
      </SidebarGroupAction>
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
            <OrganizedSessions listed={listed} showProject={allProjects} />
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
