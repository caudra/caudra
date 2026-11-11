import type { ToolCallStatus } from "@agentclientprotocol/sdk"

import type { ToolOutcome, ToolStage } from "@/acp/structured"
import type { CallWire, Execution, OutcomeDetail, ToolCallState } from "@/chat/types"

/** What one update says of where a call is in its run. A stage of null says the stage ended. */
export interface Said {
  status?: ToolCallStatus
  stage?: ToolStage | null
  outcome?: ToolOutcome
  durationMs?: number
}

/** Where a call is in its run, apart from what it shows. */
export type CallRun = Pick<ToolCallState, "wire" | "execution" | "provenance" | "outcome" | "durationMs" | "startedAt">

const STATUS_RANK: Record<ToolCallStatus, number> = { pending: 0, in_progress: 1, completed: 2, failed: 2 }
const SETTLED_RANK = STATUS_RANK.completed
const OPEN: ReadonlySet<Execution> = new Set(["drafting", "queued", "awaitingApproval", "running", "cancelling"])
const DETAILS: Record<Exclude<ToolOutcome, "cancelled">, OutcomeDetail> = {
  timeout: "timeout",
  denied: "denied",
  not_found: "notFound",
  invalid_input: "invalidInput",
  other: "other",
}

export const UNANNOUNCED_RUN: CallRun = {
  wire: { status: "pending", stage: null },
  execution: "queued",
  provenance: "ordinary",
}

/** Whether the server has yet to say how the call ended. */
export function isOpen(execution: Execution): boolean {
  return OPEN.has(execution)
}

/** A call the turn ended under stays `failed` on the wire for other clients,
 * and says `cancelled` beside it. */
export function executionOf(wire: CallWire): Execution {
  if (wire.status === "completed") return "succeeded"
  if (wire.status === "failed") return wire.outcome === "cancelled" ? "cancelled" : "failed"
  return wire.stage ?? (wire.status === "in_progress" ? "running" : "queued")
}

/** The call's run after the server said `said`. A status never goes back, a
 * call that starts or settles has no stage unless the same update names one,
 * and a call this page marked keeps the mark until the server speaks of its
 * status again. */
export function advance(run: CallRun, said: Said, now: number | null): CallRun {
  const speaks = said.status !== undefined && STATUS_RANK[said.status] >= STATUS_RANK[run.wire.status]
  const status = speaks ? said.status! : run.wire.status
  const settled = STATUS_RANK[status] === SETTLED_RANK
  const stage = settled ? null : said.stage !== undefined ? said.stage : status === run.wire.status ? run.wire.stage : null
  const outcome = said.outcome ?? run.wire.outcome
  const wire: CallWire =
    status === run.wire.status && stage === run.wire.stage && outcome === run.wire.outcome
      ? run.wire
      : { status, stage, ...(outcome === undefined ? {} : { outcome }) }
  const read = executionOf(wire)
  const execution =
    settled || (run.execution !== "cancelling" && (run.execution !== "unknown" || speaks)) ? read : run.execution
  const detail = settled && outcome !== undefined && outcome !== "cancelled" ? DETAILS[outcome] : run.outcome
  const durationMs = said.durationMs ?? run.durationMs
  const startedAt =
    run.startedAt === undefined && now !== null && run.wire.status === "pending" && status === "in_progress" ? now : run.startedAt
  if (
    wire === run.wire &&
    execution === run.execution &&
    detail === run.outcome &&
    durationMs === run.durationMs &&
    startedAt === run.startedAt
  )
    return run
  return {
    wire,
    execution,
    provenance: run.provenance,
    ...(detail === undefined ? {} : { outcome: detail }),
    ...(durationMs === undefined ? {} : { durationMs }),
    ...(startedAt === undefined ? {} : { startedAt }),
  }
}

/** The run fields of `call`, without what it shows. */
export function runOf(call: ToolCallState): CallRun {
  const { wire, execution, provenance, outcome, durationMs, startedAt } = call
  return {
    wire,
    execution,
    provenance,
    ...(outcome === undefined ? {} : { outcome }),
    ...(durationMs === undefined ? {} : { durationMs }),
    ...(startedAt === undefined ? {} : { startedAt }),
  }
}
