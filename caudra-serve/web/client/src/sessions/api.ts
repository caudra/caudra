import type { SessionInfo } from "@agentclientprotocol/sdk"

import { firstPrompt } from "@/acp/meta"
import type { TakeOverWhen } from "@/chat/types"
import { signedIn } from "@/lib/api"
import {
  sessionPlacementSchema,
  type SessionArrangement,
  type SessionPlacement,
  type SessionChange,
} from "@/sessions/meta"
import type { SpaceId } from "@/spaces/api"
import type { Fetch, TokenStorage } from "@/store/shell"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"

/** A session as the sidebar lists it, named by its first prompt. */
export interface ListedSession extends Partial<SessionArrangement> {
  id: string
  cwd: string
  title: string | null
  name: string
  updatedAt?: string
  model?: string
  firstPrompt?: string | null
  lastPrompt?: string | null
  /** The first line of the agent's latest complete reply. */
  lastReply?: string | null
  /** The node that listed it, the server's own when absent. */
  node?: NodeId
  /** The space it works in, as its status tells it. Absent also where the list names no spaces. */
  space?: SpaceId | null
}

export function listedSession(info: SessionInfo): ListedSession {
  const title = info.title ?? null
  const raw = info._meta?.caudra
  const fields: Record<string, unknown> =
    raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Record<string, unknown>) : {}
  const archivedAt =
    typeof fields.archivedAt === "string" ? Date.parse(fields.archivedAt) / 1000 : null
  const first = firstPrompt(info._meta)
  return {
    id: info.sessionId,
    cwd: info.cwd,
    title,
    name: first ?? title ?? info.sessionId,
    firstPrompt: first,
    lastPrompt: typeof fields.lastPrompt === "string" ? fields.lastPrompt : null,
    ...(typeof fields.lastReply === "string" ? { lastReply: fields.lastReply } : {}),
    ...(typeof fields.model === "string" ? { model: fields.model } : {}),
    ...(typeof fields.space === "string" || fields.space === null ? { space: fields.space } : {}),
    ...(info.updatedAt ? { updatedAt: info.updatedAt } : {}),
    ...(typeof fields.pinned === "boolean"
      ? {
          pinned: fields.pinned,
          pinOrder:
            typeof fields.pinOrder === "number" && Number.isSafeInteger(fields.pinOrder)
              ? fields.pinOrder
              : null,
          archivedAt: archivedAt !== null && Number.isFinite(archivedAt) ? archivedAt : null,
        }
      : {}),
  }
}

/** What the sidebar calls `session`: its listed title, else the title its
 * open chat was told, else its name. */
export function sessionLabel(session: ListedSession, openTitle: string | null | undefined): string {
  return session.title || openTitle || session.name
}

/** The prompt a row shows under its title `title`: the latest the session
 * was sent, else its first, on one line, or null where it only repeats the
 * title. */
export function promptSnippet(session: ListedSession, title: string): string | null {
  const prompt = (session.lastPrompt ?? session.firstPrompt)?.replace(/\s+/g, " ").trim()
  return prompt && prompt.toLowerCase() !== title.trim().toLowerCase() ? prompt : null
}

/** What the session last came to: the first line of its latest reply, else
 * the prompt {@link promptSnippet} shows. */
export function outcomeLine(session: ListedSession, title: string): string | null {
  return session.lastReply?.replace(/\s+/g, " ").trim() || promptSnippet(session, title)
}

/** A page of the server's session list, and where the next one starts. */
export interface SessionPage {
  sessions: ListedSession[]
  nextCursor: string | null
}

export function searchPath(node?: NodeId): string {
  return `${nodePrefix(node)}/sessions/search`
}

export function heldPath(node?: NodeId): string {
  return `${nodePrefix(node)}/sessions/held`
}

export function sessionPath(sessionId: string, node?: NodeId): string {
  return `${nodePrefix(node)}/sessions/${encodeURIComponent(sessionId)}`
}

export function takeOverPath(sessionId: string, node?: NodeId): string {
  return `${sessionPath(sessionId, node)}/take-over`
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
export interface SessionMatch extends Partial<SessionArrangement> {
  id: string
  title: string
  cwd: string
  time: string
  snippet: Segment[]
  /** The node that found it, the server's own when absent. */
  node?: NodeId
  /** The space it works in, as {@link ListedSession} has it. */
  space?: SpaceId | null
}

/** What a search found, and whether the server's message index was still
 * catching up, so the same search can find more when asked again. */
export interface SessionSearch {
  matches: SessionMatch[]
  indexing: boolean
}

/** Where the server has a saved session working. */
export interface SessionDirectory {
  cwd: string
}

export interface SessionsApi {
  held: () => Promise<HeldSession[]>
  /** Where the server has a saved session working now, once no worktree
   * removal is moving it, unless `signal` gives up on the answer first. */
  directory: (sessionId: string, signal?: AbortSignal) => Promise<SessionDirectory>
  /** A page of the sessions a project's or a worktree's row groups, newest
   * first, from where `cursor` says the last one ended. */
  grouped: (path: string, cursor?: string, archived?: boolean) => Promise<SessionPage>
  /** The sessions that hold `words`. `project` keeps those of one project, `space` those of a space and of the spaces in it. */
  search: (words: string, project: string | null, archived?: boolean, space?: SpaceId | null) => Promise<SessionSearch>
  patch: (id: string, patch: SessionPatch) => Promise<SessionPlacement>
  /** Asks the terminal holding a session to let go of it as `when` says,
   * and waits until the server may load it. */
  takeOver: (sessionId: string, when: TakeOverWhen) => Promise<void>
}

export type SessionPatch = SessionChange

/** Reads a node's session routes beside the chat, as the signed-in browser. */
export function sessionsApi(fetch: Fetch, storage: TokenStorage, node: NodeId): SessionsApi {
  const send = signedIn(fetch, storage)
  async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
    return (await (await send(path, { signal })).json()) as T
  }
  /** What `node` listed, naming the node when it is not the server's own. */
  function placed<T extends object>(rows: T[]): T[] {
    return node === SELF_NODE ? rows : rows.map((row) => ({ ...row, node }))
  }
  return {
    held: () => get(heldPath(node)),
    directory: (sessionId, signal) => get(sessionPath(sessionId, node), signal),
    grouped: async (path, cursor, archived = false) => {
      const query = new URLSearchParams()
      if (cursor !== undefined) query.set("cursor", cursor)
      if (archived) query.set("archived", "true")
      const page = await get<SessionPage>(`${path}${query.size ? `?${query}` : ""}`)
      return { ...page, sessions: placed(page.sessions) }
    },
    search: async (words, project, archived = false, space = null) => {
      const query = new URLSearchParams({ q: words })
      if (project !== null) {
        query.set("project", project)
      }
      if (archived) query.set("archived", "true")
      if (space !== null) query.set("space", space)
      const answer = await get<SessionSearch>(`${searchPath(node)}?${query}`)
      return { ...answer, matches: placed(answer.matches) }
    },
    patch: async (id, patch) => {
      return sessionPlacementSchema.parse(
        await (
          await send(sessionPath(id, node), {
            method: "PATCH",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(patch),
          })
        ).json()
      )
    },
    takeOver: async (sessionId, when) => {
      await send(takeOverPath(sessionId, node), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ when }),
      })
    },
  }
}
