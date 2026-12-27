/**
 * Caudra's own fields: `_meta.caudra` on updates and responses, and the
 * params of its `_caudra/*` notifications. Which fields to read follows
 * Orca's Caudra dialect; anything malformed reads as absent.
 */

import { z } from "zod"

import { refusalSchema, type Refusal } from "@/spaces/refusal"

type Json = Record<string, unknown>

const MS_PER_SECOND = 1000

export const CHANGE_REQUEST_COMPOSE_FEATURE = "changeRequestCompose"
export const PROMPT_RETRY_FEATURE = "promptRetry"
export type ComposeRequest = { sessionId: string; base: string; head: string; template?: string; noun: string }

export interface CaudraMeta {
  promptId: string | null
  toolName: string | null
  subagentId: string | null
  /** The assistant message a call's creation belongs to, where it says. */
  messageId: string | null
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

export function thinkingProgress(meta: unknown): { estimatedTokens: number | null } | "done" | null {
  const progress = record(record(record(meta)?.caudra)?.thinkingProgress)
  if (progress?.done === true) return "done"
  const estimatedTokens = count(progress?.estimatedTokens)
  return estimatedTokens !== null || progress?.estimatedTokens === null ? { estimatedTokens } : null
}

export function caudraMeta(meta: unknown): CaudraMeta {
  const caudra = record(record(meta)?.caudra)
  return {
    promptId: text(caudra?.promptId),
    toolName: text(caudra?.toolName),
    subagentId: text(caudra?.subagentId),
    messageId: text(caudra?.messageId),
  }
}

/** The commission a peer's report or outcome is about, on the user message
 * that delivered it, which the owner watches from there. */
export function peerCommission(meta: unknown): string | null {
  return text(record(record(meta)?.caudra)?.peerCommission)
}

/** How many items of a list the host left out of the browser's line limit,
 * by the count under its owner's `_meta.caudra`. */
export function omittedCount(meta: unknown): number | null {
  const omitted = count(record(record(meta)?.caudra)?.omitted)
  return omitted === 0 ? null : omitted
}

/** Whether a replayed compaction update marks where a compaction archived the
 * transcript before it, which a paged replay shows as a divider. */
export function transcriptSeam(meta: unknown): boolean {
  return record(record(meta)?.caudra)?.transcriptSeam === true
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

/** The local directory a load's `_meta.caudra.cwd` says the session works
 * in now, absent for a remote one. */
export function workingDirectory(meta: unknown): string | null {
  return text(record(record(meta)?.caudra)?.cwd)
}

/** The mode a `current_mode_update` or a load's `modes` say stays in force
 * while a switch to the selected mode waits for the session's work. */
export function modeInForce(meta: unknown): string | null {
  return text(record(record(meta)?.caudra)?.inForce)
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

const AUTH_REQUIRED_CODE = -32000

/** The provider account whose sign-in a request was refused with. */
export interface RefusedAccount {
  provider: string
  name: string
  /** The hub's name for an account it lends. */
  hubName?: string
  /** Whether a subscription login can replace the sign-in, which no key's can. */
  renewable: boolean
}

/** A turn that ended because a provider refused the sign-in. `account` is null where the server did not name it. */
export interface SignInRefusal {
  account: RefusedAccount | null
}

/** The sign-in refusal a JSON-RPC error reports, or undefined when it reports something else. */
export function signInRefusal(error: { code?: unknown; data?: unknown } | null): SignInRefusal | undefined {
  if (error?.code !== AUTH_REQUIRED_CODE) return undefined
  const data = record(error.data)
  const provider = text(data?.provider)
  const name = text(data?.providerAccount)
  if (provider === null || name === null) return { account: null }
  const hubName = text(data?.hubProviderAccount)
  return { account: { provider, name, renewable: data?.renewable === true, ...(hubName === null ? {} : { hubName }) } }
}

const limitRefusedSchema = z.object({ kind: z.literal("limitRefused"), refusal: refusalSchema })

/** What the limits of a session refused, as the data of a JSON-RPC error says it, or undefined for any other error. */
export function limitRefusal(error: { data?: unknown } | null): Refusal | undefined {
  return limitRefusedSchema.safeParse(error?.data).data?.refusal
}

export interface TurnNotice {
  sessionId: string
  promptId: string | null
  stopReason: string | null
  error: string | null
  signInRefused?: SignInRefusal
  limitRefused?: Refusal
}

export function turnNotice(params: unknown): TurnNotice | null {
  const notice = record(params)
  const sessionId = text(notice?.sessionId)
  if (sessionId === null) {
    return null
  }
  const error = notice?.error
  const signInRefused = signInRefusal(record(error))
  const limitRefused = limitRefusal(record(error))
  return {
    sessionId,
    promptId: text(notice?.promptId),
    stopReason: text(notice?.stopReason),
    error: text(error) ?? text(record(error)?.message),
    ...(signInRefused && { signInRefused }),
    ...(limitRefused && { limitRefused }),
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
  /** The session the child's conversation streams on, which a session whose
   * children have sessions of their own names when the child starts. */
  childSessionId?: string
  /** The call that started the child: the parent's, or for a child of a child, its parent's. */
  parentToolCallId?: string
  /** The session that shows `parentToolCallId`: the root for a first-level
   * child, the delegating child's session for a nested one. */
  parentSessionId?: string
  /** When it started, in milliseconds, by the server's clock. */
  startedAt?: number
  prompt?: string
  thinking?: string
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
  const childSessionId = text(report?.childSessionId)
  const parentToolCallId = text(report?.parentToolCallId)
  const parentSessionId = text(report?.parentSessionId)
  const startedSeconds = count(report?.startedAt)
  const prompt = text(report?.prompt)
  const thinking = text(report?.thinking)
  return {
    ...fields,
    ...(childSessionId === null ? {} : { childSessionId }),
    ...(parentToolCallId === null ? {} : { parentToolCallId }),
    ...(parentSessionId === null ? {} : { parentSessionId }),
    ...(startedSeconds === null ? {} : { startedAt: startedSeconds * MS_PER_SECOND }),
    ...(prompt === null ? {} : { prompt }),
    ...(thinking === null ? {} : { thinking }),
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
