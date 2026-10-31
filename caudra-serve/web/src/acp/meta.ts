/**
 * Caudra's own fields: `_meta.caudra` on updates and responses, and the
 * params of its `_caudra/*` notifications. Which fields to read follows
 * Orca's Caudra dialect; anything malformed reads as absent.
 */

type Json = Record<string, unknown>

export interface CaudraMeta {
  promptId: string | null
  toolName: string | null
  subagentId: string | null
}

function record(value: unknown): Json | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Json)
    : null
}

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value : null
}

function count(value: unknown): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null
}

export function caudraMeta(meta: unknown): CaudraMeta {
  const caudra = record(record(meta)?.caudra)
  return {
    promptId: text(caudra?.promptId),
    toolName: text(caudra?.toolName),
    subagentId: text(caudra?.subagentId),
  }
}

/** How many items of a list the host left out of the browser's line limit,
 * by the count under its owner's `_meta.caudra`. */
export function omittedCount(meta: unknown): number | null {
  const omitted = count(record(record(meta)?.caudra)?.omitted)
  return omitted === 0 ? null : omitted
}

/** What a restart cut off in a session: whether its turn was running, the
 * tasks its main chat had started, and whether Caudra restarted those. */
export interface Interrupted {
  main: boolean
  tasks: string[]
  resumed: boolean
}

/** What a load's `_meta.caudra.interrupted` says a restart cut off, which
 * the host tells only the first client to open the session. A notice not
 * shaped as the host sends one reads as absent. */
export function interrupted(meta: unknown): Interrupted | null {
  const notice = record(record(record(meta)?.caudra)?.interrupted)
  const main = notice?.main
  const tasks = notice?.tasks
  const resumed = notice?.resumed
  if (
    typeof main !== "boolean" ||
    typeof resumed !== "boolean" ||
    !Array.isArray(tasks) ||
    !tasks.every((task) => typeof task === "string")
  ) {
    return null
  }
  return main || tasks.length > 0 ? { main, tasks, resumed } : null
}

/** Whether a load's `_meta.caudra.interruptionOpen` says what a restart cut
 * off still describes the session, as no run started since. Anything but
 * `true` reads as closed. */
export function interruptionOpen(meta: unknown): boolean {
  return record(record(meta)?.caudra)?.interruptionOpen === true
}

/** Whether a request stands in for one too long for the browser, which can
 * only be declined. */
export function isReplaced(meta: unknown): boolean {
  return record(record(meta)?.caudra)?.replaced === true
}

/** The first prompt `session/list` names a session by. */
export function firstPrompt(meta: unknown): string | null {
  return text(record(record(meta)?.caudra)?.firstPrompt)
}

export interface TurnNotice {
  sessionId: string
  promptId: string | null
  stopReason: string | null
  error: string | null
}

export function turnNotice(params: unknown): TurnNotice | null {
  const notice = record(params)
  const sessionId = text(notice?.sessionId)
  if (sessionId === null) {
    return null
  }
  const error = notice?.error
  return {
    sessionId,
    promptId: text(notice?.promptId),
    stopReason: text(notice?.stopReason),
    error: text(error) ?? text(record(error)?.message),
  }
}

/** A session the server closed because its worktree was removed. */
export interface ClosedNotice {
  sessionId: string
  worktree: string
}

export function closedNotice(params: unknown): ClosedNotice | null {
  const notice = record(params)
  const sessionId = text(notice?.sessionId)
  const worktree = text(notice?.worktree)
  return sessionId === null || worktree === null ? null : { sessionId, worktree }
}

/** The session a `_caudra/session/unshown` or `_caudra/interruption/ended`
 * notice names. */
export function noticedSession(params: unknown): string | null {
  return text(record(params)?.sessionId)
}

/** What the first update storage sends of a followed session clears before it shows: all it
 * showed, or the messages whose streamed text the stored ones replace. */
export interface FollowMark {
  reset: boolean
  retire: string[]
  /** Absent leaves ownership unchanged; null says the lease was released. */
  holder: { pid: number | null; takeOver?: boolean } | null | undefined
  /** Names the one mark, which the browser acts on once whatever carries it again. */
  markId: string | null
}

export function followMark(meta: unknown): FollowMark {
  const caudra = record(record(meta)?.caudra)
  const retire = caudra?.retire
  const holder = record(caudra?.holder)
  const pid = count(holder?.pid)
  const takeOver = typeof holder?.takeOver === "boolean" ? { takeOver: holder.takeOver } : {}
  return {
    reset: caudra?.reset === true,
    retire: Array.isArray(retire) ? retire.filter((id): id is string => text(id) !== null) : [],
    markId: text(caudra?.markId),
    holder: caudra?.holder === null ? null : pid !== null || holder?.pid === null ? { pid, ...takeOver } : undefined,
  }
}

/** Why the server answered a read that asked to follow with only what it stored, if it did. */
export function notFollowedReason(result: unknown): string | null {
  return text(record(result)?.notFollowed)
}

export function resolvedRequest(params: unknown): string | number | null {
  const id = record(params)?.requestId
  return typeof id === "string" || typeof id === "number" ? id : null
}

export type SubagentState = "working" | "completed" | "failed" | "stopped"

const FINISHED_STATES: ReadonlyMap<string, SubagentState> = new Map([
  ["completed", "completed"],
  ["failed", "failed"],
  ["cancelled", "stopped"],
])

/** One `_caudra/subagent/*` notification, as a change to its row. */
export interface SubagentReport {
  sessionId: string
  subagentId: string
  label?: string
  promptId?: string
  state?: SubagentState
  tokens?: number
  activity?: string
  error?: string
  output?: string
  model?: string
  durationMs?: number
  toolCalls?: number
}

export function subagentReport(params: unknown): SubagentReport | null {
  const report = record(params)
  const sessionId = text(report?.sessionId)
  const subagentId = text(report?.subagentId)
  if (sessionId === null || subagentId === null) {
    return null
  }
  const fields: SubagentReport = { sessionId, subagentId }
  const label = text(report?.description)
  const promptId = text(report?.parentPromptId)
  const status = text(report?.status)
  const state = status === null ? undefined : FINISHED_STATES.get(status)
  const tokens = count(report?.tokensUsed)
  const activity = text(report?.activity)
  const error = text(report?.error)
  const output = text(report?.output)
  const model = text(report?.model)
  const durationMs = count(report?.durationMs)
  const toolCalls = count(report?.toolCalls ?? report?.toolCallCount)
  return {
    ...fields,
    ...(label === null ? {} : { label }),
    ...(promptId === null ? {} : { promptId }),
    ...(state === undefined ? {} : { state }),
    ...(tokens === null ? {} : { tokens }),
    ...(activity === null ? {} : { activity }),
    ...(error === null ? {} : { error }),
    ...(output === null ? {} : { output }),
    ...(model === null ? {} : { model }),
    ...(durationMs === null ? {} : { durationMs }),
    ...(toolCalls === null ? {} : { toolCalls }),
  }
}
