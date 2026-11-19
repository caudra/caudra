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
const UNSAFE_PREVIEW = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u
const REVIEW_CHARS = 32_768
const ACCESS = new Set(["read", "list", "write", "execute", "search", "connect"])
const TARGET_KIND = new Set(["file", "directory", "url", "command", "query"])

export function safePreview(value: unknown): boolean {
  if (typeof value === "string") return !UNSAFE_PREVIEW.test(value)
  return !value || typeof value !== "object" || Object.entries(value).every(([key, item]) => safePreview(key) && safePreview(item))
}

function targetRow(value: unknown): string | null {
  if (!value || typeof value !== "object" || !safePreview(value)) return null
  const row = value as Record<string, unknown>
  if (typeof row.access !== "string" || !ACCESS.has(row.access) || typeof row.kind !== "string" || !TARGET_KIND.has(row.kind) || typeof row.target !== "string" || !row.target.trim()) return null
  if (row.attributes != null && (typeof row.attributes !== "object" || Array.isArray(row.attributes) || !Object.values(row.attributes).every((a) => typeof a === "string"))) return null
  return `${row.access} ${row.kind}: ${row.target}${row.attributes ? ` ${JSON.stringify(row.attributes)}` : ""}`
}

/** Everything a text-only permission sheet must show before offering a grant. */
export function permissionReview({ toolCall, replaced, options }: PermissionAsk) {
  const meta = toolCall._meta?.caudra
  const rows = meta && typeof meta === "object" && "permissionTargets" in meta ? meta.permissionTargets : null
  const targets = Array.isArray(rows) ? rows.map(targetRow) : []
  const target = targets.length && targets.every(Boolean) ? targets.join("\n") : ""
  const tool = meta && typeof meta === "object" && "permissionTool" in meta ? meta.permissionTool : null
  const title = typeof tool === "string" && tool.trim() && safePreview(tool) && toolCall.title && safePreview(toolCall.title) ? `${tool}: ${toolCall.title}` : ""
  const input = toolCall.rawInput
  const operation = input && typeof input === "object" && !Array.isArray(input) && safePreview(input) ? JSON.stringify(input, null, 2) : ""
  const faithful = !replaced && !!title && !!target && !!operation && target.length + operation.length + title.length <= REVIEW_CHARS && options.every((o) => safePreview(o.name))
  return { faithful, title, target: target.slice(0, REVIEW_CHARS), operation: operation.slice(0, REVIEW_CHARS) }
}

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
