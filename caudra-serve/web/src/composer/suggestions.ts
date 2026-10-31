import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { Refused, type Send } from "@/lib/api"
import type { ListedSession } from "@/sessions/api"

export const MAX_SUGGESTIONS = 30
export interface Trigger {
  kind: "command" | "mention"
  query: string
  start: number
  end: number
}
export interface Suggestion {
  id: string
  label: string
  detail: string
  insert: string
}
export type FileProvider = (worktreeId: string, query: string, signal: AbortSignal) => Promise<string[]>

export function triggerAt(text: string, cursor: number): Trigger | null {
  const before = text.slice(0, cursor)
  const match = /(?:^|\s)([@/])([^\s]*)$/.exec(before)
  if (!match) return null
  const start = before.length - match[2].length - 1
  if (match[1] === "/" && (text.slice(0, start).trim() !== "" || match[2].includes("/"))) return null
  return {
    kind: match[1] === "/" ? "command" : "mention",
    query: match[2],
    start,
    end: cursor + (text.slice(cursor).match(/^\S*/)?.[0].length ?? 0),
  }
}

export function complete(text: string, trigger: Trigger, insert: string): { text: string; cursor: number } {
  const replacement = `${insert} `
  return {
    text: text.slice(0, trigger.start) + replacement + text.slice(trigger.end),
    cursor: trigger.start + replacement.length,
  }
}

export function commandSuggestions(commands: AvailableCommand[], query: string): Suggestion[] {
  return commands
    .filter((command) => command.name.toLowerCase().includes(query.toLowerCase()))
    .slice(0, MAX_SUGGESTIONS)
    .map((command) => ({
      id: command.name,
      label: `/${command.name}`,
      insert: `/${command.name}`,
      detail: [command.description, command.input?.hint].filter(Boolean).join(" · "),
    }))
}

export function sessionSuggestions(
  sessions: ListedSession[],
  query: string,
  currentId: string
): Suggestion[] {
  const search = query.replace(/^session:/, "").toLowerCase()
  return sessions
    .filter(
      (session) => session.id !== currentId && `${session.title} ${session.id}`.toLowerCase().includes(search)
    )
    .slice(0, MAX_SUGGESTIONS)
    .map((session) => ({
      id: `session:${session.id}`,
      label: session.title || session.id,
      detail: `Session · ${session.cwd ?? ""}`,
      insert: `@session:${session.id}`,
    }))
}

const pathsSchema = z.array(z.string()).max(1000)

export function fileProvider(send: Send): FileProvider {
  return async (worktreeId, query, signal) => {
    try {
      const response = await send(
        `/api/worktrees/${encodeURIComponent(worktreeId)}/quick-open?q=${encodeURIComponent(query)}`,
        { signal }
      )
      return pathsSchema
        .parse(await response.json())
        .filter((path) => !path.startsWith("/") && !path.split(/[\\/]/).includes(".."))
        .slice(0, MAX_SUGGESTIONS)
    } catch (error) {
      if (error instanceof Refused && error.status === 404) return []
      throw error
    }
  }
}
