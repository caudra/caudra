import { STOP_FAILED_KIND, controllerOf } from "@/acp/controls"
import { splitChildSession } from "@/chat/children/session"
import { UNSHOWN_TEXT } from "@/chat/reducer"
import { taskOutputNotification } from "@/chat/task-output"
import type { ChatEvent } from "@/chat/types"
import { SELF_NODE } from "@/lib/node"
import type { Msg } from "@/chat/machine/messages"
import { changeNodeChat, deliverFrom, deliverSession, emit, live, sessionKey, type Ctx } from "@/chat/machine/ctx"
import { turnTaken } from "@/chat/machine/outbox"
import { promptEchoed } from "@/chat/machine/prompts"

/** The shown session a child session belongs to, and the child, or null for a session of its own. */
export function childOf(ctx: Ctx, sessionId: string): { parent: string; subagentId: string } | null {
  const split = splitChildSession(sessionId)
  return split !== null && ctx.m.sessions[split.parent] !== undefined ? split : null
}

/** Delivers what a socket heard about a session; a child session's frames
 * go to its parent, from the parent's owner alone. */
export function deliverOwn(ctx: Ctx, key: string, sessionId: string, event: ChatEvent) {
  const child = childOf(ctx, sessionId)
  if (child === null) deliverFrom(ctx, key, sessionId, event)
  else deliverFrom(ctx, key, child.parent, { type: "child", subagentId: child.subagentId, event })
}

/** Whether the session's own owner said it, over the channel open to it now. */
function fromOwner(ctx: Ctx, { key, channel, sessionId }: { key: string; channel: number; sessionId: string }): boolean {
  return live(ctx.m, key, channel) && sessionKey(ctx.m, sessionId) === key
}

export function handleInbound(ctx: Ctx, msg: Msg): boolean {
  switch (msg.type) {
    case "RevertPending":
      if (fromOwner(ctx, msg) && (ctx.world.sessionControls[msg.sessionId]?.pendingRevert ?? false) !== msg.pending) {
        emit(ctx, { type: "SetRevertPending", sessionId: msg.sessionId, pending: msg.pending })
      }
      return true
    case "GoalStateChanged":
      if (fromOwner(ctx, msg)) emit(ctx, { type: "SetGoalState", sessionId: msg.sessionId, state: msg.state })
      return true
    case "ReceivedUpdate": {
      const { update, sessionId } = msg
      if (update.sessionUpdate === "available_commands_update") {
        emit(ctx, { type: "SetCommands", sessionId, commands: update.availableCommands })
      }
      if (update.sessionUpdate === "user_message_chunk" && update.messageId) promptEchoed(ctx, sessionId, update.messageId)
      const controller = controllerOf(msg.meta)
      if (update.sessionUpdate === "user_message_chunk" && update.messageId && controller && !ctx.m.sent[update.messageId]) {
        emit(ctx, { type: "Attribute", sessionId, messageId: update.messageId, label: controller.label })
      }
      deliverOwn(ctx, msg.key, sessionId, { type: "update", update })
      return true
    }
    case "ReceivedStructured": {
      const { notification } = msg
      const told = notification.event
      const event: ChatEvent =
        "type" in told && told.type === "prompt_progress"
          ? { type: "prefill", progress: { processed: told.processed, total: told.total, cache: told.cache }, at: ctx.now }
          : { type: "structured", notification }
      deliverOwn(ctx, msg.key, notification.sessionId, event)
      return true
    }
    case "ReceivedTask":
      deliverFrom(ctx, msg.key, msg.report.sessionId, { type: "background-task", report: msg.report })
      return true
    case "ReceivedDelivery":
      deliverOwn(ctx, msg.key, msg.notice.sessionId, { type: "notice", text: msg.notice.message, ...(msg.notice.kind === STOP_FAILED_KIND ? { ended: "error" } : {}) })
      return true
    case "GuidanceUnread":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "guidance-unread", taskId: msg.taskId })
      return true
    case "ReceivedSubagent":
      deliverFrom(ctx, msg.key, msg.report.sessionId, { type: "subagent", report: msg.report })
      return true
    case "TurnStarted":
      if (msg.promptId !== null) turnTaken(ctx, msg.promptId)
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "turn-started", promptId: msg.promptId })
      return true
    case "TurnEnded":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "turn-ended", promptId: msg.promptId, stopReason: msg.stopReason, error: msg.error })
      emit(ctx, { type: "EndRun", sessionId: msg.sessionId })
      return true
    case "RunSeen":
      if (ctx.world.sessionControls[msg.sessionId]?.runId !== msg.runId) emit(ctx, { type: "SeeRun", sessionId: msg.sessionId, runId: msg.runId })
      return true
    case "SessionClosed":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "closed", worktree: msg.worktree })
      if (fromOwner(ctx, msg) && ctx.world.sessionControls[msg.sessionId]?.goalState) emit(ctx, { type: "SetGoalState", sessionId: msg.sessionId, state: null })
      return true
    case "Unshown":
      deliverOwn(ctx, msg.key, msg.sessionId, { type: "notice", text: UNSHOWN_TEXT })
      return true
    case "InterruptionEnded":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "interruption-ended" })
      return true
    case "ModelsChanged": {
      const target = ctx.m.links[msg.key]?.target
      if (target === undefined) return true
      if (target.node === SELF_NODE) emit(ctx, { type: "SetModels", models: msg.models })
      else changeNodeChat(ctx, target, { models: msg.models })
      return true
    }
    case "ChildPageRead":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "child-page", subagentId: msg.subagentId, read: msg.read, page: msg.page })
      return true
    case "ChildPageFailed":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "child-page-failed", subagentId: msg.subagentId })
      return true
    case "OpenedChild": {
      const { [msg.sessionId]: _shown, ...others } = ctx.m.sideViews
      ctx.m.sideViews = msg.subagentId === null ? others : { ...others, [msg.sessionId]: { kind: "child", key: msg.subagentId } }
      if (msg.subagentId !== null) deliverSession(ctx, msg.sessionId, { type: "child-opened", subagentId: msg.subagentId, ...(msg.run && { run: msg.run }) })
      return true
    }
    case "OpenedShell":
      ctx.m.sideViews = { ...ctx.m.sideViews, [msg.sessionId]: { kind: "shell", ...msg.shell } }
      return true
    case "AskedEarlier":
      deliverSession(ctx, msg.sessionId, { type: "child-earlier", subagentId: msg.subagentId })
      return true
    case "StoppingChild":
      deliverSession(ctx, msg.sessionId, { type: "child-stopping", subagentId: msg.subagentId, stopping: msg.stopping })
      return true
    case "BackgroundingChild":
      deliverSession(ctx, msg.sessionId, { type: "child-background", subagentId: msg.subagentId, standing: msg.standing })
      return true
    case "TaskOutputRead":
      deliverSession(ctx, msg.sessionId, { type: "structured", notification: taskOutputNotification(msg.sessionId, msg.output) })
      return true
    case "TasksListed":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "tasks", tasks: msg.tasks })
      return true
    default:
      return false
  }
}
