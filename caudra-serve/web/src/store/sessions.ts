import type { StateCreator } from "zustand/vanilla"

import { sessionsApi, type HeldSession, type ListedSession, type SessionMatch } from "@/sessions/api"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

/** The words searched for, and what matched them once the server answers. */
export interface Search {
  words: string
  matches: SessionMatch[] | null
  error: string | null
}

export interface SessionsState {
  /** The project the sidebar lists, or every project while none is picked. */
  project: string | null
  /** The sessions of `project` listed so far, newest first, once listed. */
  listed: ListedSession[] | null
  /** Where the next page of `listed` starts, while there is one. */
  nextCursor: string | null
  /** Every directory a stored session runs in, newest activity first. */
  projects: string[]
  /** The sessions another process holds open, each with its pid where the
   * platform names it. */
  held: Record<string, number | null>
  listError: string | null
  search: Search | null
  pickProject: (project: string | null) => void
  refreshSessions: () => Promise<void>
  /** Appends the next page of `listed`, in the same project. */
  showMore: () => Promise<void>
  searchSessions: (words: string) => Promise<void>
  clearSearch: () => void
}

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function heldById(sessions: HeldSession[]): Record<string, number | null> {
  return Object.fromEntries(sessions.map((session) => [session.id, session.pid]))
}

export function createSessionsSlice(
  fetch: Fetch,
  storage: TokenStorage
): StateCreator<AppState, [], [], SessionsState> {
  return (set, get) => {
    const api = sessionsApi(fetch, storage)
    /** Counts lists and searches asked for, so only the latest one shows. */
    let listing = 0
    let searching = 0
    /** The latest list asked for that has answered, so `listing` differs
     * while a list is on its way. */
    let answered = 0
    /** Counts the lists and pages shown, so a page appends only to the list
     * it continues. */
    let revision = 0

    function showList(fields: Partial<SessionsState>) {
      revision++
      set(fields)
    }

    async function refreshSessions() {
      const attempt = ++listing
      const { project } = get()
      try {
        const [page, held, projects] = await Promise.all([
          get().listSessions(project),
          api.held().catch((): HeldSession[] => []),
          api.projects().catch(() => get().projects),
        ])
        if (attempt !== listing) {
          return
        }
        answered = attempt
        showList({
          listed: page.sessions,
          nextCursor: page.nextCursor,
          projects,
          held: heldById(held),
          listError: null,
        })
      } catch (error) {
        if (attempt === listing) {
          answered = attempt
          showList({ listError: message(error) })
        }
      }
    }

    /** Asks for nothing while a list is on its way, which starts again from
     * the newest page. */
    async function showMore() {
      const { project, listed, nextCursor } = get()
      if (listed === null || nextCursor === null || answered !== listing) {
        return
      }
      const continued = revision
      try {
        const page = await get().listSessions(project, nextCursor)
        if (revision === continued) {
          const shown = new Set(listed.map((session) => session.id))
          showList({
            listed: [...listed, ...page.sessions.filter((session) => !shown.has(session.id))],
            nextCursor: page.nextCursor,
          })
        }
      } catch (error) {
        if (revision === continued) {
          showList({ listError: message(error) })
        }
      }
    }

    function clearSearch() {
      searching++
      set({ search: null })
    }

    return {
      project: null,
      listed: null,
      nextCursor: null,
      projects: [],
      held: {},
      listError: null,
      search: null,
      pickProject: (project) => {
        showList({ project, listed: null, nextCursor: null })
        void refreshSessions()
        const { search } = get()
        if (search !== null) {
          void get().searchSessions(search.words)
        }
      },
      refreshSessions,
      showMore,
      searchSessions: async (words) => {
        const trimmed = words.trim()
        if (trimmed === "") {
          return clearSearch()
        }
        const attempt = ++searching
        set({ search: { words: trimmed, matches: null, error: null } })
        try {
          const matches = await api.search(trimmed, get().project)
          if (attempt === searching) {
            set({ search: { words: trimmed, matches, error: null } })
          }
        } catch (error) {
          if (attempt === searching) {
            set({ search: { words: trimmed, matches: [], error: message(error) } })
          }
        }
      },
      clearSearch,
    }
  }
}
