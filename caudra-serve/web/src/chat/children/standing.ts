import type { ChatSession, Execution, Subagent } from "@/chat/types"

import { CHILD_STATES, ENDINGS, GUIDANCE_QUEUED, NEEDS_ANSWER, STOPPING } from "./words"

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

/** Whether an open ask waits on the child `subagentId` or on a child it
 * started, at any depth: one asked on its session, a question naming it, or
 * a permission asked at the call that started it. */
export function childAsking(session: ChatSession | undefined, subagentId: string): boolean {
  if (session === undefined || session.asks.length === 0) return false
  const seen = new Set<string>()
  const asks = session.asks
  const waits = (id: string): boolean => {
    if (seen.has(id)) return false
    seen.add(id)
    const row = session.subagents.find((candidate) => candidate.id === id)
    const childSessionId = row?.childSessionId ?? `${session.id}/${id}`
    const asked = asks.some((ask) =>
      ask.childSessionId === childSessionId
      || (ask.kind === "question" && ask.subagentId === id)
      || (ask.kind === "permission" && ask.childSessionId === undefined && row?.parentToolCallId !== undefined && ask.toolCall.toolCallId === row.parentToolCallId)
    )
    if (asked) return true
    const entities = session.childConversations[id]?.shown.entities ?? {}
    return Object.values(entities).some((item) => {
      if (item.type !== "tool" || item.call.toolName !== DELEGATING_TOOL) return false
      const nested = session.delegations[item.id]
      return nested !== undefined && waits(nested)
    })
  }
  return waits(subagentId)
}

/** What the card's head says of a child: while it works, that it waits on
 * an answer, else that it is stopping, else that guidance waits for it;
 * once it ends, how. A child that was stopped is neutral, never failed. */
export function childStanding(subagent: Subagent | undefined, asking: boolean): Standing {
  switch (subagent?.state ?? "working") {
    case "working":
      if (asking) return { word: NEEDS_ANSWER, execution: "awaitingApproval", tone: "attention" }
      if (subagent?.stopping) return { word: STOPPING, execution: "cancelling", tone: null }
      if (subagent?.queuedGuidance?.length) return { word: GUIDANCE_QUEUED, execution: "running", tone: null }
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
