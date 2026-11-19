import { draftOf, nestedChild, put, settled, toolKey, type Draft } from "@/chat/draft"
import type { ChatSession, Subagent } from "@/chat/types"

import { DELEGATING_TOOL } from "../standing"
import { vendorCardKey } from "./ids"

/** Which card a delegating call draws for the child it started: a child with
 * a session of its own draws a delegation card, a Vendor child its card,
 * once the task list linked it to the call. */
export function cardKind(subagent: Subagent | undefined): "delegation" | "vendor" {
  return subagent !== undefined && subagent.childSessionId === undefined ? "vendor" : "delegation"
}

/** The children a delegating call the session shows started: the parent's
 * own calls, and its Vendor children's, under their projected ids, each on
 * its own row or on the row of the batch that ran it. */
function drawnAtCalls(session: ChatSession): Set<string> {
  const drawn = new Set<string>()
  for (const [callId, subagentId] of Object.entries(session.delegations)) {
    const call = session.entities[toolKey(callId)]
    if ((call?.type === "tool" && call.call.toolName === DELEGATING_TOOL) || nestedChild(session.entities, callId) !== null) drawn.add(subagentId)
  }
  return drawn
}

/** The session with each Vendor child's card in one place: under the call
 * that started it while that call shows, else as a row of its own. */
export function placeVendorCards(session: ChatSession): ChatSession {
  if (session.childTier === "sessions" || session.subagents.length === 0) return session
  const drawn = drawnAtCalls(session)
  let draft: Draft | null = null
  for (const row of session.subagents) {
    const card = session.entities[vendorCardKey(row.id)]
    if (card?.type !== "subagent") continue
    const anchored = drawn.has(row.id)
    if (anchored === (card.anchored === true)) continue
    draft ??= draftOf(session, null, null)
    const { anchored: _was, ...unanchored } = card
    put(draft, anchored ? { ...unanchored, anchored: true } : unanchored)
  }
  return draft === null ? session : settled(draft)
}
