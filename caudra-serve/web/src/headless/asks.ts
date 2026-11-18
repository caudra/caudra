import type { PermissionOption, PermissionOptionKind } from "@agentclientprotocol/sdk"

import type { AskAnswer } from "@/acp/connection"
import { DEFERRED_ANSWER, questionReply } from "@/acp/controls"
import {
  DISMISS,
  DISMISS_HINT,
  LATER,
  LATER_HINT,
  NEXT,
  NEXT_HINT,
  PUT_ASIDE,
  PUT_ASIDE_HINT,
  TIP_DISMISS,
  TIP_LATER,
  TIP_NEXT,
  TIP_PUT_ASIDE,
} from "@/chat/ask-words"
import { askingChild } from "@/chat/children/session"
import { isDeferred, type QuestionAsk } from "@/chat/question"
import type { Ask, RequestId } from "@/chat/types"
import { useApp } from "@/store"

export type Answer = (requestId: RequestId, answer: AskAnswer) => void
export type PermissionAsk = Extract<Ask, { kind: "permission" }>

export const UNTITLED_ASK = "Allow this tool call?"
const REJECTS: ReadonlySet<PermissionOptionKind> = new Set(["reject_once", "reject_always"])

export function rejects(kind: PermissionOptionKind): boolean {
  return REJECTS.has(kind)
}

/** The options a permission ask offers: all of them, or only the rejections
 * where it stands in for a call too long to show. */
export function shownOptions(ask: PermissionAsk): PermissionOption[] {
  return ask.replaced ? ask.options.filter((option) => rejects(option.kind)) : ask.options
}

/** What the seat offers the ask it shows. */
export interface AskSeat {
  sessionId: string
  /** Shows the next question put off, or null where no other waits. */
  next: (() => void) | null
  /** Hides every question put off until the person opens them again. */
  putAside: () => void
}

/** One keyed action of the footer: its button's words, its tooltip, and the
 * word the hint row gives its key. */
export interface FooterAction {
  label: string
  tip: string
  hint: string
  run: () => void
}

/** Later on the agent's own question it waits on; Next on one put off, where another waits. */
export function laterAction(ask: QuestionAsk, answer: Answer, seat: AskSeat): FooterAction | null {
  if (ask.replaced || ask.source !== null) return null
  if (isDeferred(ask)) return seat.next && { label: NEXT, tip: TIP_NEXT, hint: NEXT_HINT, run: seat.next }
  if (ask.delivery?.kind !== "deferrable") return null
  return { label: LATER, tip: TIP_LATER, hint: LATER_HINT, run: () => answer(ask.requestId, DEFERRED_ANSWER) }
}

/** Dismiss sends the note along; a question put off is put aside instead, as nothing waits on it. */
export function dismissAction(ask: QuestionAsk, answer: Answer, seat: AskSeat, note: string): FooterAction {
  if (isDeferred(ask)) return { label: PUT_ASIDE, tip: TIP_PUT_ASIDE, hint: PUT_ASIDE_HINT, run: seat.putAside }
  return { label: DISMISS, tip: TIP_DISMISS, hint: DISMISS_HINT, run: () => answer(ask.requestId, questionReply(null, note)) }
}

/** Stops what asked `ask`, while it works: the child that asked, or else the
 * session's run. Its note goes to the composer. */
export function useStopFromAsk(sessionId: string, ask: Ask): (() => void) | null {
  const asker = askingChild(ask)
  const working = useApp((state) => {
    const session = state.sessions[sessionId]
    if (asker === null) return session?.turn != null
    return session?.readiness === "ready" && session.subagents.some((row) => row.id === asker && row.state === "working" && !row.stopping)
  })
  const stopFromAsk = useApp((state) => state.stopFromAsk)
  return working ? () => stopFromAsk(sessionId, ask.requestId, asker) : null
}
