import type { ChatSession, Subagent } from "@/chat/types"

/** `delegations` without the calls that start `subagentId`. A child whose
 * `spawned` named no session of its own is a Vendor child, whose card is a
 * timeline row: the task list may have linked it before that frame came. */
export function unlinked(delegations: ChatSession["delegations"], subagentId: string): ChatSession["delegations"] {
  const kept = Object.entries(delegations).filter(([, child]) => child !== subagentId)
  return kept.length === Object.keys(delegations).length ? delegations : Object.fromEntries(kept)
}

/** Which card a delegating call draws for the child it started: a child with
 * a session of its own draws a delegation card, a Vendor child its timeline
 * card. A Vendor child is linked to its call only after a reload, where its
 * `spawned`, which draws that card as a row of its own, never came again. */
export function cardKind(subagent: Subagent | undefined): "delegation" | "vendor" {
  return subagent !== undefined && subagent.childSessionId === undefined ? "vendor" : "delegation"
}
