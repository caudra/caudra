import type { NodeId } from "@/lib/node"
import type { Applies } from "@/settings/api"

export type Outcome = "saved" | "unchanged" | "skipped" | "refused" | "changed" | "not_attempted" | "offline" | "failed" | "not_sent" | "unknown"
export const OUTCOMES: readonly Outcome[] = ["saved", "unchanged", "skipped", "refused", "changed", "not_attempted", "offline", "failed", "not_sent", "unknown"]
export const OUTCOME_LABELS: Record<Outcome, string> = {
  saved: "Saved",
  unchanged: "Already set",
  skipped: "Skipped",
  refused: "Refused",
  changed: "Changed on the node",
  not_attempted: "Not attempted",
  offline: "Offline",
  failed: "Failed",
  not_sent: "Not sent",
  unknown: "Outcome unknown",
}
export const NOT_SENT_DETAIL = "Caudra stopped before sending the change, so the node did not save it."
export const UNKNOWN_DETAIL = "Caudra sent the change, but the page stopped before the node answered. Check the node to see whether it saved it."

/** What one setting or provider came to on a node. */
export interface ItemResult {
  key: string
  label: string
  outcome: Outcome
  reason: string | null
  applies?: Applies
}

/** What a node came to: the outcome of its first change that did not save, else of the rest, and each setting or
 * provider's own. A node left out before it was read has no items. */
export interface NodeResult {
  node: NodeId
  label: string
  outcome: Outcome
  reason: string | null
  applies?: Applies
  /** The revision the node's next request goes against: the last a saved write answered, else the one read. Absent
   * for a node nothing was sent to. */
  revision?: string
  items: ItemResult[]
}

/** How many results came out each way, such as "2 saved, 1 failed". */
export function outcomeSummary(results: readonly Pick<NodeResult, "outcome">[]): string {
  return OUTCOMES.flatMap((outcome) => {
    const count = results.filter((result) => result.outcome === outcome).length
    return count === 0 ? [] : [`${count} ${OUTCOME_LABELS[outcome].toLowerCase()}`]
  }).join(", ")
}

/** Where a write stands before its node answers: waiting its turn, or sent. */
export type Unanswered = "queued" | "sending"

/** What a page keeps of a run so a reload mid-run still shows how far it got: names and outcomes, never a value. */
export interface Receipt {
  title: string
  kind: "setting" | "strategy"
  /** Every key or provider the run copies, which `title` may shorten. */
  names: string[]
  at: number
  nodes: { label: string; outcome: Outcome | Unanswered }[]
}

export const RECEIPT_KEY = "caudra-bulk-apply"

/** What a receipt's node came to once its page stopped: a write never sent saved nothing, and one sent may have. */
export const settledOutcome = (outcome: Outcome | Unanswered): Outcome => (outcome === "queued" ? "not_sent" : outcome === "sending" ? "unknown" : outcome)

/** What a receipt says in one line. */
export const receiptText = (receipt: Receipt) => `${receipt.title}: ${outcomeSummary(receipt.nodes.map((node) => ({ outcome: settledOutcome(node.outcome) })))}.`
