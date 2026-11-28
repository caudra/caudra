import type { SubagentReport, SubagentState } from "@/acp/meta"
import { defined } from "@/chat/draft"
import { NO_PREFILL, prefillAfter, stopped, type Prefill } from "@/chat/prefill"
import type { Ask, ChatEvent, ChatSession, ChildBackground, ChildTier, Subagent } from "@/chat/types"
import { parentInvocation, type Task, type TaskRun, type TranscriptPage } from "@/orchestration/model"

import {
  applyEarlier,
  applyEnd,
  applyLive,
  applyPage,
  applyReadFailed,
  applySave,
  compose,
  newConversation,
  nextRead,
  startRead,
  type ChildConversation,
  type PageRead,
} from "./reconcile"
import { projectedId } from "./vendor/ids"
import { CHILD_STATES, ENDINGS } from "./words"

const AGENT_TASK = "agent"
const BLOCKED_TASK = "blocked"
const MS_PER_SECOND = 1000
/** How an agent task names its end, as its child's state. */
const TASK_ENDS: ReadonlyMap<string, SubagentState> = new Map([
  ["succeeded", "completed"],
  [BLOCKED_TASK, "completed"],
  ["failed", "failed"],
  ["interrupted", "failed"],
  ["cancelled", "stopped"],
])

/** What a card's head says of a child whose task ended as `status`, or null
 * for a status that is no end. */
export function taskEndWord(status: string): string | null {
  if (status === BLOCKED_TASK) return ENDINGS.blocked
  const state = TASK_ENDS.get(status)
  return state === undefined ? null : CHILD_STATES[state]
}

/** The session a child session id belongs to, and the child: `<parent>/<subagentId>`. */
export function splitChildSession(sessionId: string): { parent: string; subagentId: string } | null {
  const slash = sessionId.indexOf("/")
  return slash <= 0 || slash === sessionId.length - 1 ? null : { parent: sessionId.slice(0, slash), subagentId: sessionId.slice(slash + 1) }
}

/** The child a question or form came from: the one whose session asked it,
 * or the one a question names; null for the session's own. */
export function askingChild(ask: Ask): string | null {
  if (ask.childSessionId !== undefined) return splitChildSession(ask.childSessionId)?.subagentId ?? null
  return ask.kind === "question" ? ask.subagentId : null
}

/** The session of the child `subagentId` of `session`: the one its row names, else `<parent>/<subagentId>`. */
export function childSessionOf(session: ChatSession, subagentId: string): string {
  return session.subagents.find((row) => row.id === subagentId)?.childSessionId ?? `${session.id}/${subagentId}`
}

/** The children from the root `session` down to `subagentId`, outermost
 * first, each the one whose session started the next. The path ends at a
 * child the root started, at a parent the root does not list, or where the
 * parents loop. Empty where the root does not list `subagentId`. */
export function childPath(session: ChatSession, subagentId: string): Subagent[] {
  const path: Subagent[] = []
  let row = session.subagents.find((candidate) => candidate.id === subagentId)
  while (row !== undefined && !path.includes(row)) {
    path.unshift(row)
    const parent = row.parentSessionId
    if (parent === undefined || parent === session.id) break
    row = session.subagents.find((candidate) => childSessionOf(session, candidate.id) === parent)
  }
  return path
}

/** The key the root `rootId` holds the child that the call `callId` of the
 * session `callSessionId` started under: the call id alone for the root's own
 * calls, or one a server that names no session gave, else scoped by its session,
 * as call ids are unique only within a session. */
export function delegationKey(rootId: string, callSessionId: string | undefined, callId: string): string {
  return callSessionId === undefined || callSessionId === rootId ? callId : `${callSessionId}\n${callId}`
}

/** The child the call `callId` shown in the session `callSessionId` started, by
 * the root `session`'s map: where a server named the session, else by the call alone. */
export function delegatedAt(session: ChatSession, callSessionId: string, callId: string): string | undefined {
  return session.delegations[delegationKey(session.id, callSessionId, callId)] ?? session.delegations[callId]
}

function childEvent(event: ChatEvent): boolean {
  switch (event.type) {
    case "reset":
    case "ready":
    case "subagent":
    case "child":
    case "child-page":
    case "child-page-failed":
    case "child-earlier":
    case "child-opened":
    case "child-stopping":
    case "child-background":
    case "tasks":
      return true
    case "structured":
      return "type" in event.notification.event && (event.notification.event.type === "task_transcript_saved" || event.notification.event.type === "task_guidance_queued")
    default:
      return false
  }
}

/** A child the page holds no frames of, or a past run of one, read from its saved pages alone. */
function pagedConversation(session: ChatSession, subagentId: string, run: TaskRun | undefined): ChildConversation {
  if (run !== undefined) return newConversation(subagentId, null, null, true, run)
  const childSessionId = session.subagents.find((row) => row.id === subagentId)?.childSessionId ?? null
  return newConversation(subagentId, childSessionId, null, true)
}

/** What the child of an agent task stands at: working until the task names how it ended. */
function taskState(task: Task): SubagentState {
  return TASK_ENDS.get(task.state) ?? "working"
}

/** What the task list adds to the child's row: when it started by the
 * server's clock, how it ended where its row has not heard, and what it
 * reported. */
function listed(row: Subagent, task: Task): Subagent {
  const state = row.state === "working" ? taskState(task) : row.state
  return {
    ...row,
    state,
    startedAt: row.startedAt ?? task.created_at * MS_PER_SECOND,
    ...defined({
      durationMs: row.durationMs ?? task.duration_ms,
      output: row.output ?? task.result_preview,
      reports: task.reports?.length ? task.reports : undefined,
      blocked: task.state === BLOCKED_TASK ? true : undefined,
      background: task.background ? true : undefined,
    }),
  }
}

/** The row of a child only the task list names. */
export function listedChild(task: Task): Subagent {
  return listed({ id: task.task_id, label: task.label, state: "working", tokens: null, activity: null, error: null }, task)
}

/** The child after a move to the background was asked, confirmed, or answered without one.
 * Only a working child is asked to move. */
function backgrounded(row: Subagent, standing: ChildBackground): Subagent {
  const { backgrounding: _asked, ...rest } = row
  switch (standing) {
    case "asked":
      return row.backgrounding || row.state !== "working" ? row : { ...row, backgrounding: true }
    case "moved":
      return { ...rest, background: true }
    case "kept":
      return row.backgrounding ? rest : row
  }
}

/** The tier a report tells: a `spawned`, the only report that names the
 * child's label, names its session where children have sessions. */
function spawnedTier(report: SubagentReport): ChildTier | null {
  if (report.childSessionId !== undefined) return "sessions"
  return report.label === undefined ? null : "vendor"
}

/** The tier a saved page tells: one for a child with a session of its own
 * always says whether its transcript was dropped, and a Vendor page never does. */
function pageTier(page: TranscriptPage): ChildTier {
  return page.dropped === undefined ? "vendor" : "sessions"
}

/** The id the parent shows the call that started `task` under, where a
 * Vendor child started it: that child's calls are projected on the parent
 * under the child's id, while the task list names the call by its own. */
function projectedCall(task: Task, tasks: readonly Task[]): string | null {
  const invocation = parentInvocation(task)
  const owner = invocation === null ? undefined : tasks.find((candidate) => candidate.invocation_id === invocation)
  return owner === undefined ? null : projectedId(owner.task_id, task.call_id)
}

/** The text of a user chunk the child's conversation shows. */
function userText(event: ChatEvent): string | null {
  if (event.type !== "update" || event.update.sessionUpdate !== "user_message_chunk") return null
  return event.update.content.type === "text" ? event.update.content.text : null
}

/** The child, with the guidance `text` shows it taking no longer queued. */
function tookGuidance(row: Subagent, text: string): Subagent {
  const queued = row.queuedGuidance ?? []
  const taken = queued.findIndex((guidance) => text.includes(guidance.text))
  if (taken === -1) return row
  const { queuedGuidance: _taken, ...rest } = row
  const left = queued.filter((_, index) => index !== taken)
  return left.length === 0 ? rest : { ...rest, queuedGuidance: left }
}

/** Applies what `events` say of the session's children, after the session
 * itself took them: `wasReady` is whether it was ready before them, so a
 * child first heard of during a load is drawn on its saved pages. */
export function reduceChildren(session: ChatSession, events: readonly ChatEvent[], now: number | null, wasReady: boolean): ChatSession {
  if (!events.some(childEvent)) return session
  let conversations = session.childConversations
  let delegations = session.delegations
  let subagents = session.subagents
  let tier = session.childTier
  let prefills = session.childPrefill
  let learned = false
  let ready = wasReady
  /** Only a session of the child's own is certain: a `spawned` naming one,
   * or a frame on it. Anything else tells a tier nothing else told. */
  const learn = (told: ChildTier | null, certain: boolean) => {
    if (told === null || told === tier || (tier !== null && !certain)) return
    tier = told
    learned = true
  }
  const change = (subagentId: string, apply: (conversation: ChildConversation) => ChildConversation, create?: () => ChildConversation) => {
    const known = conversations[subagentId] ?? create?.()
    if (known === undefined) return
    const next = apply(known)
    if (next !== conversations[subagentId]) conversations = { ...conversations, [subagentId]: next }
  }
  const patch = (subagentId: string, apply: (row: Subagent) => Subagent) => {
    let changed = false
    const next = subagents.map((row) => {
      if (row.id !== subagentId) return row
      const patched = apply(row)
      changed ||= patched !== row
      return patched
    })
    if (changed) subagents = next
  }
  const dropPrefill = (subagentId: string) => {
    if (!Object.hasOwn(prefills, subagentId)) return
    const { [subagentId]: _dropped, ...rest } = prefills
    prefills = rest
  }
  /** Whether the child is known to have ended, after which its late frames draw nothing. A child
   * heard of first by its frames has no row yet and works. */
  const ended = (subagentId: string) => {
    const state = subagents.find((row) => row.id === subagentId)?.state
    return state !== undefined && state !== "working"
  }
  const changePrefill = (subagentId: string, apply: (prefill: Prefill) => Prefill) => {
    const known = prefills[subagentId] ?? NO_PREFILL
    const next = apply(known)
    if (next === known) return
    if (next === NO_PREFILL) dropPrefill(subagentId)
    else prefills = { ...prefills, [subagentId]: next }
  }
  const working = (apply: (row: Subagent) => Subagent) => (row: Subagent) => (row.state === "working" ? apply(row) : row)
  const kept = (conversation: ChildConversation) => conversation
  const forget = (subagentId: string) => {
    dropPrefill(subagentId)
    if (!Object.hasOwn(conversations, subagentId)) return
    const { [subagentId]: _forgotten, ...rest } = conversations
    conversations = rest
  }
  /** Draws a child whose `spawned` this page never heard at the call that
   * started it, as its session's tier draws it: one with a session of its
   * own on its saved pages, a Vendor child as its card under that call. */
  const place = (subagentId: string, callId: string, known: ChildTier) => {
    if (delegations[callId] === undefined) delegations = { ...delegations, [callId]: subagentId }
    if (known === "vendor") {
      forget(subagentId)
      return
    }
    const childSessionId = `${session.id}/${subagentId}`
    patch(subagentId, (row) => (row.childSessionId === undefined ? { ...row, childSessionId } : row))
    change(subagentId, kept, () => compose(newConversation(subagentId, childSessionId, callId, true)))
  }
  for (const event of events) {
    switch (event.type) {
      case "reset":
        conversations = {}
        delegations = {}
        prefills = {}
        tier = null
        ready = false
        break
      case "ready":
        ready = true
        break
      case "subagent": {
        const { subagentId, childSessionId, parentToolCallId, parentSessionId, state } = event.report
        const told = spawnedTier(event.report)
        learn(told, told === "sessions")
        if (told === "vendor" && tier === "vendor") forget(subagentId)
        if (childSessionId !== undefined) {
          const linked = (conversation: ChildConversation) =>
            conversation.parentToolCallId !== null || parentToolCallId === undefined ? conversation : { ...conversation, parentToolCallId }
          change(subagentId, linked, () => compose(newConversation(subagentId, childSessionId, parentToolCallId ?? null, !ready)))
        }
        if (parentToolCallId !== undefined) {
          const key = delegationKey(session.id, parentSessionId, parentToolCallId)
          if (delegations[key] !== subagentId) delegations = { ...delegations, [key]: subagentId }
        }
        if (state !== undefined && state !== "working") {
          change(subagentId, (conversation) => applyEnd(conversation, now))
          dropPrefill(subagentId)
        }
        break
      }
      case "child": {
        learn("sessions", true)
        if (!ended(event.subagentId)) changePrefill(event.subagentId, (prefill) => prefillAfter(prefill, event.event))
        change(event.subagentId, (conversation) => applyLive(conversation, event.event, now), () => compose(newConversation(event.subagentId, `${session.id}/${event.subagentId}`, null, !ready)))
        const text = userText(event.event)
        if (text !== null) patch(event.subagentId, (row) => tookGuidance(row, text))
        break
      }
      case "child-stopping":
        changePrefill(event.subagentId, (prefill) => stopped(prefill, event.stopping))
        patch(event.subagentId, working((row) => {
          if (event.stopping) return row.stopping ? row : { ...row, stopping: true }
          const { stopping: _refused, ...rest } = row
          return rest
        }))
        break
      case "child-background":
        patch(event.subagentId, (row) => backgrounded(row, event.standing))
        break
      case "child-page":
        learn(pageTier(event.page), false)
        change(event.subagentId, (conversation) => applyPage(conversation, event.read, event.page))
        break
      case "child-page-failed":
        learn("vendor", false)
        change(event.subagentId, applyReadFailed)
        break
      case "child-earlier":
        change(event.subagentId, applyEarlier)
        break
      case "child-opened":
        change(event.subagentId, kept, () => pagedConversation({ ...session, subagents }, event.subagentId, event.run))
        break
      case "tasks":
        for (const task of event.tasks) {
          if (task.kind !== AGENT_TASK) continue
          const known = subagents.find((row) => row.id === task.task_id)
          const projected = tier === "sessions" ? null : projectedCall(task, event.tasks)
          const callId = projected ?? task.call_id
          if ((projected !== null || known !== undefined) && delegations[callId] === undefined) delegations = { ...delegations, [callId]: task.task_id }
          if (task.background) {
            if (known !== undefined) patch(task.task_id, (row) => listed(row, task))
            continue
          }
          if (known === undefined) {
            subagents = [...subagents, listedChild(task)]
            if (tier === null) change(task.task_id, kept, () => compose(newConversation(task.task_id, null, task.call_id, true)))
            else place(task.task_id, callId, tier)
            continue
          }
          const { childSessionId } = known
          if (childSessionId !== undefined) {
            change(task.task_id, kept, () => compose(newConversation(task.task_id, childSessionId, task.call_id, true)))
          }
          patch(task.task_id, (row) => listed(row, task))
        }
        break
      case "structured": {
        const told = event.notification.event
        if (!("type" in told)) break
        if (told.type === "task_transcript_saved") change(told.taskId, (conversation) => applySave(conversation, told))
        if (told.type === "task_guidance_queued") {
          patch(told.task_id, working((row) => ({
            ...row,
            queuedGuidance: [...(row.queuedGuidance ?? []).filter((guidance) => guidance.id !== told.superseded), { id: told.id, text: told.text }],
          })))
        }
        break
      }
    }
  }
  const settled = tier
  if (learned && settled !== null) {
    for (const [subagentId, conversation] of Object.entries(conversations)) {
      const callId = conversation.parentToolCallId
      if (callId === null || delegations[callId] !== undefined) continue
      if (subagents.find((row) => row.id === subagentId)?.childSessionId === undefined) place(subagentId, callId, settled)
    }
  }
  const same = conversations === session.childConversations && delegations === session.delegations && subagents === session.subagents
  return same && tier === session.childTier && prefills === session.childPrefill
    ? session
    : { ...session, childConversations: conversations, delegations, subagents, childTier: tier, childPrefill: prefills }
}

/** What a child's view shows of the conversation `key`: its rows, else the
 * calls its parent was told of, else why it shows neither. */
export type ChildShown = "rows" | "calls" | "loading" | "empty" | "failed" | "unavailable" | "needs-update"

/** What the view of the conversation `key` of `session` shows, on a server that reads transcripts from their end where `tail`. */
export function childShown(session: ChatSession | undefined, key: string, tail: boolean): ChildShown {
  if (session === undefined) return "unavailable"
  const conversation = session.childConversations[key]
  if (conversation?.shown.turns.order.length) return "rows"
  if (session.children[key]?.length) return "calls"
  if (conversation === undefined) return "unavailable"
  if (!conversation.paged) return "empty"
  if (!tail) return "needs-update"
  const { history } = conversation
  if (history.reading !== null) return "loading"
  if (history.failed) return session.childTier === "vendor" ? "unavailable" : "failed"
  return history.snapshotId === undefined ? "loading" : "empty"
}

/** The reads each child of `session` needs now, marked as under way. A
 * session still loading reads nothing: its replay may yet name what it holds. */
export function childReads(session: ChatSession): { session: ChatSession; reads: { subagentId: string; read: PageRead }[] } {
  const reads: { subagentId: string; read: PageRead }[] = []
  if (session.readiness !== "ready") return { session, reads }
  let conversations = session.childConversations
  for (const [subagentId, conversation] of Object.entries(session.childConversations)) {
    const read = nextRead(conversation)
    if (read === null) continue
    reads.push({ subagentId, read })
    conversations = { ...conversations, [subagentId]: startRead(conversation, read) }
  }
  return { session: reads.length === 0 ? session : { ...session, childConversations: conversations }, reads }
}
