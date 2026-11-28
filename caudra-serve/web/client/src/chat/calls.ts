import type { ToolCallStatus } from "@agentclientprotocol/sdk"

import type { Abandonment, ToolOutcome, ToolStage } from "@/acp/structured"
import type { CallWire, Execution, OutcomeDetail, Provenance, ToolCallState } from "@/chat/types"

/** What one update says of where a call is in its run. A stage of null says
 * the stage ended. A provenance, abandonment or outcome of null says a new
 * run starts under the id of one the model left behind. */
export interface Said {
  status?: ToolCallStatus
  stage?: ToolStage | null
  outcome?: ToolOutcome | null
  durationMs?: number
  provenance?: Exclude<Provenance, "ordinary"> | null
  revised?: true
  abandoned?: Abandonment | null
}

/** Where a call is in its run, apart from what it shows. */
export type CallRun = Pick<ToolCallState, "wire" | "execution" | "provenance" | "revised" | "abandoned" | "outcome" | "durationMs" | "startedAt">

const STATUS_RANK: Record<ToolCallStatus, number> = { pending: 0, in_progress: 1, completed: 2, failed: 2 }
const SETTLED_RANK = STATUS_RANK.completed
/** A call is early until the response takes or leaves it, and whichever of
 * the two comes first holds until a new run starts under its id. */
const PROVENANCE_RANK: Record<Provenance, number> = { ordinary: 0, early: 1, adopted: 2, abandoned: 2 }
const OPEN: ReadonlySet<Execution> = new Set(["drafting", "queued", "awaitingApproval", "running", "cancelling"])
const UNSTARTED: ReadonlySet<Execution> = new Set(["drafting", "queued", "awaitingApproval"])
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

/** Whether the call has yet to start: the model still writes it, or it waits its turn or an approval. */
export function isUnstarted(execution: Execution): boolean {
  return UNSTARTED.has(execution)
}

/** A call the turn ended under stays `failed` on the wire for other clients,
 * and says `cancelled` beside it. */
export function executionOf(wire: CallWire): Execution {
  if (wire.status === "completed") return "succeeded"
  if (wire.status === "failed") return wire.outcome === "cancelled" ? "cancelled" : "failed"
  return wire.stage ?? (wire.status === "in_progress" ? "running" : "queued")
}

/** Whether `said` starts a new run under the id of a run the model left
 * behind, which leaves nothing of the old run's clock, outcome or provenance. */
export function clears(said: Said): boolean {
  return said.provenance === null || said.abandoned === null || said.outcome === null
}

/** The call's run after the server said `said`. A status never goes back, a
 * call that starts or settles has no stage unless the same update names one,
 * a call this page marked keeps the mark until the server speaks of its
 * status again, and a call once taken or left stays so until a new run
 * starts under its id. */
export function advance(run: CallRun, said: Said, now: number | null): CallRun {
  if (clears(said)) return advance(UNANNOUNCED_RUN, { ...said, provenance: said.provenance ?? undefined, abandoned: undefined, outcome: undefined }, now)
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
  const named = said.provenance ?? undefined
  const provenance = named !== undefined && PROVENANCE_RANK[named] > PROVENANCE_RANK[run.provenance] ? named : run.provenance
  const revised = provenance === "adopted" ? (said.revised ?? run.revised) : run.revised
  const abandoned = provenance === "abandoned" ? (said.abandoned ?? run.abandoned) : run.abandoned
  if (
    wire === run.wire &&
    execution === run.execution &&
    detail === run.outcome &&
    durationMs === run.durationMs &&
    startedAt === run.startedAt &&
    provenance === run.provenance &&
    revised === run.revised &&
    abandoned === run.abandoned
  )
    return run
  return {
    wire,
    execution,
    provenance,
    ...(revised === undefined ? {} : { revised }),
    ...(abandoned === undefined ? {} : { abandoned }),
    ...(detail === undefined ? {} : { outcome: detail }),
    ...(durationMs === undefined ? {} : { durationMs }),
    ...(startedAt === undefined ? {} : { startedAt }),
  }
}

/** The run fields of `call`, without what it shows. */
export function runOf(call: ToolCallState): CallRun {
  const { wire, execution, provenance, revised, abandoned, outcome, durationMs, startedAt } = call
  return {
    wire,
    execution,
    provenance,
    ...(revised === undefined ? {} : { revised }),
    ...(abandoned === undefined ? {} : { abandoned }),
    ...(outcome === undefined ? {} : { outcome }),
    ...(durationMs === undefined ? {} : { durationMs }),
    ...(startedAt === undefined ? {} : { startedAt }),
  }
}
