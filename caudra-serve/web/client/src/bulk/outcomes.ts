import type { NodeId } from "@/lib/node"
import type { Applies } from "@/settings/api"

export type Outcome = "saved" | "unchanged" | "skipped" | "refused" | "changed" | "not_attempted" | "failed"
export const OUTCOMES: readonly Outcome[] = ["saved", "unchanged", "skipped", "refused", "changed", "not_attempted", "failed"]
export const OUTCOME_LABELS: Record<Outcome, string> = {
  saved: "Saved",
  unchanged: "Already set",
  skipped: "Skipped",
  refused: "Refused",
  changed: "Changed on the node",
  not_attempted: "Not attempted",
  failed: "Failed",
}

export interface NodeResult {
  node: NodeId
  label: string
  outcome: Outcome
  reason: string | null
  applies?: Applies
}

/** How many results came out each way, such as "2 saved, 1 failed". */
export function outcomeSummary(results: readonly Pick<NodeResult, "outcome">[]): string {
  return OUTCOMES.flatMap((outcome) => {
    const count = results.filter((result) => result.outcome === outcome).length
    return count === 0 ? [] : [`${count} ${OUTCOME_LABELS[outcome].toLowerCase()}`]
  }).join(", ")
}

/** What a page keeps of a run so a reload mid-run still shows how far it got: names and outcomes, never a value. */
export interface Receipt {
  title: string
  at: number
  nodes: { label: string; outcome: Outcome | "pending" }[]
}

export const RECEIPT_KEY = "caudra-bulk-apply"
export const UNFINISHED = "unfinished"

/** What a receipt says in one line, nodes it never heard back from named. */
export function receiptText(receipt: Receipt): string {
  const pending = receipt.nodes.filter((node) => node.outcome === "pending").map((node) => node.label)
  const done = outcomeSummary(receipt.nodes.flatMap((node) => (node.outcome === "pending" ? [] : [{ outcome: node.outcome }])))
  const unfinished = pending.length === 0 ? "" : `${done === "" ? "" : ", "}${pending.length} ${UNFINISHED} (${pending.join(", ")})`
  return `${receipt.title}: ${done}${unfinished}.`
}
