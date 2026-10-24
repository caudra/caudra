import type { SessionInfo } from "@agentclientprotocol/sdk"

import { firstPrompt } from "@/acp/meta"
import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"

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
export const PROJECTS_PATH = "/api/sessions/projects"

/** A session another process holds open, and that process where the
 * platform names it. */
export interface HeldSession {
  id: string
  pid: number | null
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

export interface SessionsApi {
  held: () => Promise<HeldSession[]>
  /** Every directory a stored session runs in, newest activity first. */
  projects: () => Promise<string[]>
  search: (words: string, project: string | null) => Promise<SessionMatch[]>
}

/** Reads the session routes beside the chat, as the signed-in browser. */
export function sessionsApi(fetch: Fetch, storage: TokenStorage): SessionsApi {
  async function get<T>(path: string): Promise<T> {
    const token = storage.getItem(DEVICE_TOKEN)
    const response = await fetch(path, {
      headers: token ? { Authorization: `Bearer ${token}` } : {},
    })
    if (!response.ok) {
      throw new Error((await response.text()) || `${response.status} ${response.statusText}`)
    }
    return (await response.json()) as T
  }
  return {
    held: () => get(HELD_PATH),
    projects: () => get(PROJECTS_PATH),
    search: (words, project) => {
      const query = new URLSearchParams({ q: words })
      if (project !== null) {
        query.set("project", project)
      }
      return get(`${SEARCH_PATH}?${query}`)
    },
  }
}
