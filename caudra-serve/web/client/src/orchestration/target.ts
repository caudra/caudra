import { listedChild } from "@/chat/children/session"
import type { ShellTarget } from "@/chat/side-view"
import type { ChatSession, Subagent } from "@/chat/types"

import { ACTIVE_STATES, parentInvocation, runKey, taskAgent, type Task, type TaskRun } from "./model"

const AGENT_KIND = "agent"
const SHELL_KIND = "shell"
const CANCELLING = "cancelling"

type Children = Pick<ChatSession, "subagents" | "childConversations">
type Run = Pick<Task, "kind" | "task_id" | "invocation_id" | "state">

/** The conversation of one run of a task, as a view opens it. */
export interface ChildTarget {
  /** The root session the task runs under. */
  sessionId: string
  taskId: string
  invocationId: string
  /** The live child the run is, while it is the task's current run; null for a past run. */
  childId: string | null
}

/** The live child the run of `task` is, or null for a past run: one that
 * works is the current run, and so is one whose child the page holds while
 * the conversation it holds of that child, if any, is that run. */
function liveChild(task: Run, session: Children | undefined): string | null {
  const row = session === undefined ? undefined : taskAgent(task, session.subagents)
  const id = row?.id ?? task.task_id
  if (ACTIVE_STATES.has(task.state) || task.state === CANCELLING) return id
  const live = session?.childConversations[id]
  if (live === undefined) return row === undefined ? null : id
  return live.run === null && (live.history.invocationId ?? task.invocation_id) === task.invocation_id ? id : null
}

/** The run `task` names, of the root session `sessionId`, as a view opens it. */
export function childTarget(sessionId: string, task: Run, session: Children | undefined): ChildTarget {
  return { sessionId, taskId: task.task_id, invocationId: task.invocation_id, childId: liveChild(task, session) }
}

/** The key the target's conversation is kept under: the live child's, or its past run's own. */
export function conversationKey(target: ChildTarget): string {
  return target.childId ?? runKey(target)
}

/** The past run a read of the target names, which `openChild` takes, or undefined where it follows the task. */
export function pastRun(target: ChildTarget): TaskRun | undefined {
  return target.childId === null ? { taskId: target.taskId, invocationId: target.invocationId } : undefined
}

/** The past run of `task` that the conversation key `key` holds, which `openChild` takes, or undefined for a live child's key. */
export function pastRunOf(task: Pick<Task, "task_id" | "invocation_id">, key: string): TaskRun | undefined {
  const run = { taskId: task.task_id, invocationId: task.invocation_id }
  return key === runKey(run) ? run : undefined
}

/** The task id a stop, guide or move names for the target, or null for a past run, which takes none. */
export function actionTaskId(target: ChildTarget): string | null {
  return target.childId === null ? null : target.taskId
}

/** The key of the conversation an agent task opens, where the session reads
 * task transcripts or holds a row of its child: null for a shell task. */
export function conversationOf(task: Run, session: Children | undefined, transcripts: boolean): string | null {
  if (task.kind !== AGENT_KIND) return null
  const live = liveChild(task, session)
  if (live === null) return transcripts ? runKey({ taskId: task.task_id, invocationId: task.invocation_id }) : null
  return transcripts || session?.subagents.some((row) => row.id === live) ? live : null
}

/** The child whose conversation started `task`, by the key the session keeps it under, or null for the session's own. */
export function taskOwner(task: Task, tasks: readonly Task[], rows: readonly Subagent[]): string | null {
  const invocation = parentInvocation(task)
  const owner = invocation === null ? undefined : tasks.find((agent) => agent.invocation_id === invocation)
  return owner === undefined ? null : (taskAgent(owner, rows)?.id ?? owner.task_id)
}

/** The command a shell task runs, by the call that started it in its owner's conversation, or null for any other task. */
export function shellOfTask(task: Task, tasks: readonly Task[], rows: readonly Subagent[]): ShellTarget | null {
  return task.kind === SHELL_KIND ? { callId: task.call_id, lane: taskOwner(task, tasks, rows), taskId: task.task_id } : null
}

/** Whether the shell task `listed` is the command `shown`: by its task, else by the call that started it in the same conversation. */
export function sameShellTask(listed: ShellTarget | null, shown: ShellTarget): boolean {
  if (listed === null) return false
  return shown.taskId === undefined ? listed.callId === shown.callId && listed.lane === shown.lane : listed.taskId === shown.taskId
}

/** The row a view shows for `task`: its live child's while the run is the
 * current one, else the row the task list makes of it. */
export function listedSubagent(session: Children | undefined, task: Task): Subagent {
  const live = liveChild(task, session)
  return (live === null ? undefined : session?.subagents.find((row) => row.id === live)) ?? listedChild(task)
}

/** The run of `tasks` the conversation key `key` names: the past run its run
 * key names, else the newest run of the task or invocation it names. */
export function taskOfKey(tasks: readonly Task[], key: string): Task | undefined {
  const named = tasks.filter((task) => task.task_id === key || task.invocation_id === key)
  const newest = named.reduce<Task | undefined>((held, task) => (held === undefined || task.created_at > held.created_at ? task : held), undefined)
  return tasks.find((task) => runKey({ taskId: task.task_id, invocationId: task.invocation_id }) === key) ?? newest
}
