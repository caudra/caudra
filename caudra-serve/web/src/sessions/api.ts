import type { SessionInfo } from "@agentclientprotocol/sdk"

import { firstPrompt } from "@/acp/meta"
import type { TakeOverWhen } from "@/chat/types"
import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

/** A session as the sidebar lists it, named by its first prompt. */
export interface ListedSession {
  id: string
  cwd: string
  title: string | null
  name: string
}

export function listedSession(info: SessionInfo): ListedSession {
  const title = info.title ?? null
  return {
    id: info.sessionId,
    cwd: info.cwd,
    title,
    name: firstPrompt(info._meta) ?? title ?? info.sessionId,
  }
}

/** A page of the server's session list, and where the next one starts. */
export interface SessionPage {
  sessions: ListedSession[]
  nextCursor: string | null
}

export const SEARCH_PATH = "/api/sessions/search"
export const HELD_PATH = "/api/sessions/held"

export function sessionPath(sessionId: string): string {
  return `/api/sessions/${encodeURIComponent(sessionId)}`
}

export function takeOverPath(sessionId: string): string {
  return `${sessionPath(sessionId)}/take-over`
}

/** A session another process holds open, that process where the platform
 * names it, and whether the server can ask it to let go. */
export interface HeldSession {
  id: string
  pid: number | null
  takeOver: boolean
}

export interface Segment {
  text: string
  matched: boolean
}

/** A search hit: the session, where it runs, and the part of it that
 * matched. */
export interface SessionMatch {
  id: string
  title: string
  cwd: string
  time: string
  snippet: Segment[]
}

/** Where the server has a saved session working, and whether that is a
 * remote workspace, which no worktree removal moves. */
export interface SessionDirectory {
  cwd: string
  remote: boolean
}

export interface SessionsApi {
  held: () => Promise<HeldSession[]>
  /** Where the server has a saved session working now, once no worktree
   * removal is moving it, unless `signal` gives up on the answer first. */
  directory: (sessionId: string, signal?: AbortSignal) => Promise<SessionDirectory>
  /** A page of the sessions a project's or a worktree's row groups, newest
   * first, from where `cursor` says the last one ended. */
  grouped: (path: string, cursor?: string) => Promise<SessionPage>
  search: (words: string, project: string | null) => Promise<SessionMatch[]>
  /** Asks the terminal holding a session to let go of it as `when` says,
   * and waits until the server may load it. */
  takeOver: (sessionId: string, when: TakeOverWhen) => Promise<void>
}

/** Reads the session routes beside the chat, as the signed-in browser. */
export function sessionsApi(fetch: Fetch, storage: TokenStorage): SessionsApi {
  const send = signedIn(fetch, storage)
  async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
    return (await (await send(path, { signal })).json()) as T
  }
  return {
    held: () => get(HELD_PATH),
    directory: (sessionId, signal) => get(sessionPath(sessionId), signal),
    grouped: (path, cursor) => get(cursor === undefined ? path : `${path}?${new URLSearchParams({ cursor })}`),
    search: (words, project) => {
      const query = new URLSearchParams({ q: words })
      if (project !== null) {
        query.set("project", project)
      }
      return get(`${SEARCH_PATH}?${query}`)
    },
    takeOver: async (sessionId, when) => {
      await send(takeOverPath(sessionId), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ when }),
      })
    },
  }
}
