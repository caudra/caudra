import type { AvailableCommand } from "@agentclientprotocol/sdk"
import { z } from "zod"

import { draftRefusal, fileMention, type Draft } from "@/composer/draft"
import { Refused, type Send } from "@/lib/api"
import type { ListedSession } from "@/sessions/api"
import { nodePrefix, type NodeId } from "@/lib/node"

export const MAX_SUGGESTIONS = 30
const COMMAND_TOKEN = /^\/(\S+)/
const MENTION_TOKEN = /(^|\s)@("[^"\n]+"|\S+)/g
const LINE_RANGE = /:\d+(?:-\d+)?$/
const SESSION_PREFIX = "session:"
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
  /** The heading the suggestion lists under, when it differs from the one before. */
  group?: string
}
export type FileProvider = (worktreeId: string, query: string, signal: AbortSignal, node?: NodeId) => Promise<string[]>
export interface TokenRange {
  kind: "command" | "mention"
  start: number
  end: number
}
export interface KnownTokens {
  commands: ReadonlySet<string>
  sessions: ReadonlySet<string>
  files: ReadonlySet<string>
}

function mentionTarget(token: string): string | null {
  if (!token.startsWith('"')) return token
  try {
    const target: unknown = JSON.parse(token)
    return typeof target === "string" ? target : null
  } catch {
    return null
  }
}

function resolves(target: string, known: KnownTokens): boolean {
  if (target.startsWith(SESSION_PREFIX)) return known.sessions.has(target.slice(SESSION_PREFIX.length))
  return known.files.has(target) || known.files.has(target.replace(LINE_RANGE, ""))
}

export function tokenRanges(text: string, known: KnownTokens): TokenRange[] {
  const command = COMMAND_TOKEN.exec(text)
  const ranges: TokenRange[] =
    command && known.commands.has(command[1]) ? [{ kind: "command", start: 0, end: command[0].length }] : []
  for (const match of text.matchAll(MENTION_TOKEN)) {
    const target = mentionTarget(match[2])
    if (target === null || !resolves(target, known)) continue
    const start = match.index + match[1].length
    ranges.push({ kind: "mention", start, end: start + 1 + match[2].length })
  }
  return ranges
}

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

/** A file choice links the worktree file rather than pasting its path as plain text. */
export function completeDraft(draft: Draft, trigger: Trigger, item: Suggestion, cwd: string | null) {
  if (trigger.kind === "mention" && item.detail === "File" && cwd) {
    const link = fileMention(cwd, item.id)
    if (!link) return { error: "Choose a file inside this session's worktree." } as const
    const next = { ...draft, text: draft.text.slice(0, trigger.start) + draft.text.slice(trigger.end), attachments: [...draft.attachments, link] }
    const error = draftRefusal(next)
    if (error) return { error } as const
    return { draft: next, cursor: trigger.start } as const
  }
  const { text, cursor } = complete(draft.text, trigger, item.insert)
  return { draft: { ...draft, text }, cursor } as const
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
  return async (worktreeId, query, signal, node) => {
    try {
      const response = await send(
        `${nodePrefix(node)}/worktrees/${encodeURIComponent(worktreeId)}/quick-open?q=${encodeURIComponent(query)}`,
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
