import { caudraMeta } from "@/acp/meta"
import { toolKey } from "@/chat/draft"
import type { Ask, ChatSession, Execution, Subagent } from "@/chat/types"

import { askingChild, childSessionOf, delegatedAt } from "./session"
import { CHILD_STATES, ENDINGS, GUIDANCE_QUEUED, IN_BACKGROUND, itOrSubagentOf, NEEDS_ANSWER, STOPPING, subagentOf } from "./words"

/** The tool whose calls start children. */
export const DELEGATING_TOOL = "task"

/** How a child stands, as its card's head says it. */
export interface Standing {
  word: string
  execution: Execution
  tone: "attention" | "warning" | "failed" | null
}

/** What a child said last, and what heads it. */
export interface Ending {
  title: (typeof ENDINGS)[keyof typeof ENDINGS]
  text: string | null
  error: string | null
}

/** Whether `ask` is a permission asked at the call that started `row`, in
 * the session that shows that call: the root where the server names none. */
function askedAtStart(session: ChatSession, ask: Ask, row: Subagent | undefined): boolean {
  if (ask.kind !== "permission" || row?.parentToolCallId === undefined || ask.toolCall.toolCallId !== row.parentToolCallId) return false
  return (ask.childSessionId ?? session.id) === (row.parentSessionId ?? session.id)
}

/** The child that `ask`, asked in a child's session at a call it shows, is
 * about: one that call started, which asks there once the server no longer
 * sees the call the child asked about. */
export function nestedAsker(subagents: readonly Subagent[], ask: Ask): Subagent | undefined {
  if (ask.kind !== "permission" || ask.childSessionId === undefined) return undefined
  return subagents.find((row) => row.parentSessionId === ask.childSessionId && row.parentToolCallId === ask.toolCall.toolCallId)
}

/** The children that may have asked `ask`, a permission asked on the root at
 * the call that started the first-level child `from`: `from` while it works,
 * and each working child under it whose delegator ended, as the server asks
 * for one of those at the root's call its chain started from. */
function rootCallAsk(subagents: readonly Subagent[], ask: Ask): { from: Subagent; askers: Subagent[] } | undefined {
  if (ask.kind !== "permission" || ask.childSessionId !== undefined) return undefined
  const firstLevel = (row: Subagent) => row.parentSessionId === undefined || !subagents.some((other) => other.childSessionId === row.parentSessionId)
  const from = subagents.find((row) => row.parentToolCallId === ask.toolCall.toolCallId && firstLevel(row))
  if (from === undefined) return undefined
  const askers = from.state === "working" ? [from] : []
  const visit = (delegator: Subagent) => {
    if (delegator.childSessionId === undefined) return
    for (const row of subagents) {
      if (row.parentSessionId !== delegator.childSessionId) continue
      if (row.state === "working" && delegator.state !== "working") askers.push(row)
      visit(row)
    }
  }
  visit(from)
  return { from, askers }
}

/** The child under a first-level one whose delegator ended, where it is the
 * only child that can have asked `ask` at the root's call. */
function soleRootCallAsker(subagents: readonly Subagent[], ask: Ask): string | undefined {
  const atRoot = rootCallAsk(subagents, ask)
  return atRoot?.askers.length === 1 && atRoot.askers[0] !== atRoot.from ? atRoot.askers[0].id : undefined
}

/** Who the attention seat says asked `ask`: the child a nested delegator's
 * call started, the one child that can have asked at a root's call, or, where
 * several can, the first-level child they descend from, said as such. */
export function askerName(subagents: readonly Subagent[], ask: Ask): string | null {
  const nested = nestedAsker(subagents, ask)
  if (nested !== undefined) return nested.label
  const atRoot = rootCallAsk(subagents, ask)
  if (atRoot === undefined) return null
  const { from, askers } = atRoot
  if (askers.length <= 1) return (askers[0] ?? from).label
  return askers.includes(from) ? itOrSubagentOf(from.label) : subagentOf(from.label)
}

/** The child `ask` waits on itself, or null for the session's own: the one
 * a nested delegator's call started, the one whose session asked or a
 * question names, the one a permission at a root call can only have come
 * from or whose start it is about, else the one whose call it is about. */
export function askerOf(session: ChatSession, ask: Ask): string | null {
  const nested = nestedAsker(session.subagents, ask)
  if (nested !== undefined) return nested.id
  const child = askingChild(ask)
  if (child !== null || ask.kind !== "permission") return child
  const started = soleRootCallAsker(session.subagents, ask) ?? session.subagents.find((row) => askedAtStart(session, ask, row))?.id
  if (started !== undefined) return started
  const asked = session.entities[toolKey(ask.toolCall.toolCallId)]
  return asked?.type === "tool" ? asked.call.subagentId : caudraMeta(ask.toolCall._meta).subagentId
}

/** Whether an open ask waits on the child `subagentId` or on a child it
 * started, at any depth: one asked on its session, a question naming it, a
 * permission asked at the call that started it, or one asked at its
 * first-level ancestor's root call that only it can have asked. */
export function childAsking(session: ChatSession | undefined, subagentId: string): boolean {
  if (session === undefined || session.asks.length === 0) return false
  const seen = new Set<string>()
  const asks = session.asks
  const waits = (id: string): boolean => {
    if (seen.has(id)) return false
    seen.add(id)
    const row = session.subagents.find((candidate) => candidate.id === id)
    const childSessionId = childSessionOf(session, id)
    const asked = asks.some((ask) =>
      ask.childSessionId === childSessionId
      || (ask.kind === "question" && ask.subagentId === id)
      || askedAtStart(session, ask, row)
      || soleRootCallAsker(session.subagents, ask) === id
    )
    if (asked) return true
    const entities = session.childConversations[id]?.shown.entities ?? {}
    return Object.values(entities).some((item) => {
      if (item.type !== "tool" || item.call.toolName !== DELEGATING_TOOL) return false
      const nested = delegatedAt(session, childSessionId, item.id)
      return nested !== undefined && waits(nested)
    })
  }
  return waits(subagentId)
}

/** What the card's head says of a child: while it works, that it waits on
 * an answer, else that it is stopping, else that guidance waits for it, else
 * that it runs in the background;
 * once it ends, how. A child that was stopped is neutral, never failed.
 * `waiting` is how much guidance its task lists, where the session lists
 * any; else the guidance the session said it queued counts. */
export function childStanding(subagent: Subagent | undefined, asking: boolean, waiting: number | null = null): Standing {
  switch (subagent?.state ?? "working") {
    case "working":
      if (asking) return { word: NEEDS_ANSWER, execution: "awaitingApproval", tone: "attention" }
      if (subagent?.stopping) return { word: STOPPING, execution: "cancelling", tone: null }
      if (waiting ?? subagent?.queuedGuidance?.length) return { word: GUIDANCE_QUEUED, execution: "running", tone: null }
      if (subagent?.background) return { word: IN_BACKGROUND, execution: "running", tone: null }
      return { word: CHILD_STATES.working, execution: "running", tone: null }
    case "completed":
      return subagent?.blocked
        ? { word: ENDINGS.blocked, execution: "succeeded", tone: "warning" }
        : { word: CHILD_STATES.completed, execution: "succeeded", tone: null }
    case "failed":
      return { word: CHILD_STATES.failed, execution: "failed", tone: "failed" }
    case "stopped":
      return { word: CHILD_STATES.stopped, execution: "cancelled", tone: null }
  }
}

/** What the card shows under its steps: the answer of a child that
 * finished, its blocker, how it failed, or else the latest report it sent
 * or what it had when it stopped. */
export function childEnding(subagent: Subagent): Ending | null {
  const output = subagent.output || null
  const report = subagent.reports?.at(-1) ?? null
  const ending = (title: Ending["title"], text: string | null, error: string | null = null) =>
    text === null && error === null ? null : { title, text, error }
  switch (subagent.state) {
    case "failed":
      return ending(ENDINGS.error, output, subagent.error)
    case "completed":
      return ending(subagent.blocked ? ENDINGS.blocked : ENDINGS.result, output ?? report)
    case "stopped":
      return ending(ENDINGS.update, output ?? report)
    case "working":
      return ending(ENDINGS.update, report)
  }
}
