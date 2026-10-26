import { RefreshCwIcon, SearchIcon, XIcon } from "lucide-react"
import { useState, type FormEvent } from "react"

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
import { baseName } from "@/lib/paths"
import type { ListedSession, Segment, SessionMatch } from "@/sessions/api"
import { SessionStatus, SessionSubagents, useHasStatus } from "@/status/session-status"
import { useApp } from "@/store"

export { IN_A_TERMINAL } from "@/status/session-status"

export const NO_SESSIONS = "No sessions yet."
export const SHOW_MORE = "Show more"
export const SEARCH_LABEL = "Search"
export const SESSIONS_LABEL = "Sessions"
const SEARCHING = "Searching…"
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
      <SearchIcon aria-hidden className="pointer-events-none absolute left-2 size-4 text-muted-foreground" />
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

function SessionRow({ session, showProject }: { session: ListedSession; showProject: boolean }) {
  const open = useApp((state) => state.open)
  const active = useApp((state) => state.activeSessionId === session.id)
  const held = useApp((state) => Object.hasOwn(state.held, session.id))
  const hasStatus = useHasStatus(session.id)
  return (
    <SidebarMenuItem>
      <SidebarMenuButton
        size={showProject || hasStatus ? "lg" : "default"}
        isActive={active}
        onClick={() => open(session)}
        title={session.name}
        data-testid="session-row"
        data-session-id={session.id}
        data-held={held}
        className={showProject && hasStatus ? "h-auto py-1.5" : undefined}
      >
        <span className="flex min-w-0 flex-col">
          <span className="truncate">{session.name}</span>
          {showProject && (
            <span className="truncate font-mono text-xs text-muted-foreground">{baseName(session.cwd)}</span>
          )}
          <SessionStatus id={session.id} />
        </span>
      </SidebarMenuButton>
      <SessionSubagents id={session.id} />
    </SidebarMenuItem>
  )
}

function Snippet({ segments }: { segments: Segment[] }) {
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
        onClick={() => open({ id: match.id, cwd: match.cwd, title: match.title })}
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
    return <Note text={noMatches(search.words)} testId="no-matches" />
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

/** The newest sessions of the picked row, a page at a time, or what a
 * search found. A page can hold none of the project's sessions and still
 * not be the last, so the list is empty only once no page is left. */
export function SessionList() {
  const listed = useApp((state) => state.listed)
  const allProjects = useApp((state) => state.group === null)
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
          <SidebarMenu data-testid="sessions">
            {listed.map((session) => (
              <SessionRow key={session.id} session={session} showProject={allProjects} />
            ))}
            {more && <ShowMore />}
          </SidebarMenu>
        )}
      </SidebarGroupContent>
    </SidebarGroup>
  )
}
