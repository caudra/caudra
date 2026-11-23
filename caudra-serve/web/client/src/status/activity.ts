import { cut } from "@/chat/budget"
import { isSecretAsk } from "@/chat/question"
import { headerOf } from "@/chat/tools/model"
import { lastTurn } from "@/chat/turns"
import type { Ask, ChatSession } from "@/chat/types"

export const READY = "Ready"
export const STOPPING_TURN = "Stopping…"
export const AWAITING_APPROVAL = "Waiting for your approval"
export const AWAITING_ANSWER = "Waiting for your answer"
export const AWAITING_SECRET = "Waiting for a secret"
export const WRITING = "Writing…"
export const THINKING = "Thinking…"
export const WORKING = "Working…"
const ACTIVITY_CHARS = 60

export type ActivityKind = "ready" | "waiting" | "stopping" | "working"

export interface Activity {
  kind: ActivityKind
  text: string
}

export type ActivitySource = Pick<ChatSession, "turn" | "asks" | "openCalls" | "entities" | "turns">

/** The newest call that is running, said as its header says it: "Running bun test". */
function runningCall(session: ActivitySource): string | null {
  for (let index = session.openCalls.length - 1; index >= 0; index--) {
    const item = session.entities[session.openCalls[index]]
    if (item?.type !== "tool" || item.call.execution !== "running") continue
    const { verb, target } = headerOf(item.call)
    return cut(target === "" ? `${verb}…` : `${verb} ${target}`, ACTIVITY_CHARS)
  }
  return null
}

function awaiting(asks: Ask[]): string {
  if (asks.some((ask) => ask.kind === "permission")) return AWAITING_APPROVAL
  return asks.some(isSecretAsk) ? AWAITING_SECRET : AWAITING_ANSWER
}

/** What the turn is doing now, in a few words: what waits on the person
 * first, then a stop under way, the call running, or what the model writes. */
export function activityOf(session: ActivitySource): Activity {
  if (session.asks.length > 0) return { kind: "waiting", text: awaiting(session.asks) }
  if (session.turn === null) return { kind: "ready", text: READY }
  if (session.turn.stopping) return { kind: "stopping", text: STOPPING_TURN }
  const call = runningCall(session)
  if (call !== null) return { kind: "working", text: call }
  const last = lastTurn(session.turns)?.items.at(-1)
  const item = last === undefined ? undefined : session.entities[last]
  const text = item?.type === "message" ? (item.role === "thought" ? THINKING : item.role === "agent" ? WRITING : WORKING) : WORKING
  return { kind: "working", text }
}

export function sameActivity(one: Activity, other: Activity): boolean {
  return one.kind === other.kind && one.text === other.text
}
