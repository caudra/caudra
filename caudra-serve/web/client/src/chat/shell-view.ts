import { shellConflict, type ShellCall, type ShellConflict } from "@/acp/shell"
import type { TaskReport } from "@/acp/tasks"
import { isOpen } from "@/chat/calls"
import { nestedChild, toolKey } from "@/chat/draft"
import type { ShellTarget } from "@/chat/side-view"
import { liveCallOutput, liveTaskOutput } from "@/chat/task-output"
import { commandOf, exitLabel, settledOutput, STATE_LABELS } from "@/chat/tools/model"
import { nestedCallOf, parsedOutput, type NestedCall } from "@/chat/tools/nested"
import { toolEntry } from "@/chat/tools/registry"
import type { ChatSession, Execution, LiveTaskOutput, ToolCallState, ToolItem } from "@/chat/types"

/** Marks what opens a shell command's view, by the call that started it, for focus to go back to. */
export const OPENS_SHELL = "data-opens-shell"
export const OPEN_OUTPUT = "Open output"
export const CLOSE_OUTPUT = "Close output"
export const SHELL_COMMAND = "Shell command"
export const SHELL_COMMAND_ACTIONS = "Command actions"
export const STOP_COMMAND = "Stop command"
export const STOP_FOREGROUND_KEEPS = "The command stops now. The turn goes on without it."
export const LIVE_OUTPUT_UNAVAILABLE = "Live output unavailable"
export const LIVE_OUTPUT_LATER = "This server sends a background command's output once it ends."
export const OUTPUT_NOT_HERE = "This page has no record of this command."
export const SHELL_CONFLICTS: Record<ShellConflict, string> = {
  settled: "The command already ended.",
  inBackground: "The command already runs in the background.",
  unmovable: "This command cannot run in the background.",
  stayed: "The session has no room for another background task, so the command stays in the turn.",
}

/** The call that started `shell`, as a stop or move names it. */
export function shellCall({ callId, lane }: ShellTarget): ShellCall {
  return { toolCallId: callId, ...(lane !== null && { subagentId: lane }) }
}

/** A refused stop or move in words, or the failure as it came. */
export function shellRefusal(error: unknown): unknown {
  const conflict = shellConflict(error)
  return conflict === null ? error : new Error(SHELL_CONFLICTS[conflict])
}

/** Where a shell runs, when a subagent's conversation runs it. */
export function ownerText(owner: string): string {
  return `in ${owner}`
}

/** The first line of `command`, or what names a command that does not say what it runs. */
export function shellTitle(command: string | null): string {
  return command?.split("\n", 1)[0].trim() || SHELL_COMMAND
}

/** The name of the region that shows what `command` prints. */
export function outputLabel(command: string): string {
  return `Output of ${command}`
}

/** The state a background task reports before it says one. */
export const RUNNING_TASK = "running"
export const TASK_EXECUTIONS: Readonly<Record<string, Execution>> = {
  queued: "queued",
  running: "running",
  cancelling: "cancelling",
  completed: "succeeded",
  succeeded: "succeeded",
  failed: "failed",
  timed_out: "failed",
  cancelled: "cancelled",
}

const NOT_STARTED: ReadonlySet<Execution> = new Set(["drafting", "queued", "awaitingApproval"])

/** Whether `call` runs a shell command that started, whose output a view can show. */
export function opensOutput(call: Pick<ToolCallState, "structured" | "toolName" | "execution">): boolean {
  return toolEntry(call.structured?.card?.family, call.toolName).drafts === "command" && !NOT_STARTED.has(call.execution)
}

/** What a session holds of the shell command its side view shows. */
export interface ShownShell {
  /** The call that started it, where the page holds it as a row of its own. */
  item: ToolItem | null
  /** The batch or snippet whose row holds the call that started it, where one ran it. */
  runner: ToolItem | null
  /** That call, as the runner's row draws it. */
  nested: NestedCall | null
  /** The background task it runs as, null while it holds its turn. */
  taskId: string | null
  /** How the task ended, once the session heard. */
  report: TaskReport | null
  /** What the task printed so far while it runs, where the server said. */
  live: LiveTaskOutput | null
  /** The call's rows are the child's own conversation's, not the calls its parent was told of. */
  childRows: boolean
}

/** How a shell command stands, as its view's pill says. */
export interface ShellStanding {
  execution: Execution
  label: string
}

/** What `session` holds of the shell command `target`. A command moved to the
 * background after its view opened is found by the call that started it. */
export function shownShell(session: ChatSession | undefined, { callId, lane, taskId }: ShellTarget): ShownShell {
  if (session === undefined) return { item: null, runner: null, nested: null, taskId: taskId ?? null, report: null, live: null, childRows: false }
  const key = toolKey(callId)
  const childRows = lane !== null && session.children[lane]?.includes(key) !== true
  const entities = childRows ? session.childConversations[lane]?.shown.entities : session.entities
  const called = entities?.[key]
  const ran = called === undefined && entities !== undefined ? nestedChild(entities, callId) : null
  const runner = ran === null ? undefined : entities?.[toolKey(ran.root)]
  const moved = taskId ?? liveCallOutput(session, callId, lane ?? undefined)?.taskId ?? null
  const task = moved === null ? undefined : entities?.[`task:${moved}`]
  return {
    item: called?.type === "tool" ? called : null,
    runner: runner?.type === "tool" ? runner : null,
    nested: runner?.type === "tool" ? nestedCallOf(runner, callId) : null,
    taskId: moved,
    report: task?.type === "task" ? task.task : null,
    live: moved === null ? null : liveTaskOutput(session, moved),
    childRows,
  }
}

/** The same as `b` where it matters: the nested call is drawn afresh from its runner's row, so the row decides. */
export function sameShell(a: ShownShell, b: ShownShell): boolean {
  return a.item === b.item && a.runner === b.runner && a.taskId === b.taskId && a.report === b.report && a.live === b.live && a.childRows === b.childRows
}

/** What a command a batch or snippet ran printed so far, as its runner's row keeps it. */
export function nestedTail({ runner, nested }: ShownShell): string {
  return (nested?.ranBy && runner?.call.childTails?.[nested.ranBy.id]) ?? ""
}

function reportExit(report: TaskReport | null): string | null {
  if (report?.signal != null) return `Signal ${report.signal}`
  return report?.exitCode ? `Exit ${report.exitCode}` : null
}

/** How `shell` stands: its task's state once it runs as one, else its call's, with how it exited once it ended. */
export function shellStanding({ item, nested, taskId, report }: ShownShell): ShellStanding {
  if (taskId !== null) {
    const execution = TASK_EXECUTIONS[report?.state ?? RUNNING_TASK] ?? "unknown"
    return { execution, label: (isOpen(execution) ? null : reportExit(report)) ?? STATE_LABELS[execution] }
  }
  const execution = item?.call.execution ?? nested?.execution ?? "unknown"
  const output = item === null ? parsedOutput(nested?.output) : settledOutput(item.call)
  return { execution, label: (isOpen(execution) ? null : exitLabel(output)) ?? STATE_LABELS[execution] }
}

/** The command `shell` runs, where its call or task says. */
export function shellCommand({ item, nested, report }: ShownShell): string | null {
  return (item && commandOf(item.call.rawInput)) ?? (nested && commandOf(nested.input)) ?? report?.command ?? null
}

/** What `shell` printed, as its view shows it now. */
export function shellOutputText(shown: ShownShell): string {
  const { item, nested, taskId, report, live } = shown
  if (taskId !== null) return live?.tail ?? report?.output ?? ""
  const output = item === null ? parsedOutput(nested?.output) : settledOutput(item.call)
  if (output !== null && "Shell" in output) return [output.Shell.stdout, output.Shell.stderr].filter(Boolean).join("\n")
  return item === null ? nestedTail(shown) : (item.call.tail ?? "")
}
