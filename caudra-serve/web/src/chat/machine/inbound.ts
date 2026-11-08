import { controllerOf } from "@/acp/controls"
import { UNSHOWN_TEXT } from "@/chat/reducer"
import { SELF_NODE } from "@/lib/node"
import type { Msg } from "@/chat/machine/messages"
import { changeNodeChat, deliverFrom, emit, type Ctx } from "@/chat/machine/ctx"

export function handleInbound(ctx: Ctx, msg: Msg): boolean {
  switch (msg.type) {
    case "ReceivedUpdate": {
      const { update, sessionId } = msg
      if (update.sessionUpdate === "available_commands_update") {
        emit(ctx, { type: "SetCommands", sessionId, commands: update.availableCommands })
      }
      const controller = controllerOf(msg.meta)
      if (update.sessionUpdate === "user_message_chunk" && update.messageId && controller && !ctx.m.sent[update.messageId]) {
        emit(ctx, { type: "Attribute", sessionId, messageId: update.messageId, label: controller.label })
      }
      deliverFrom(ctx, msg.key, sessionId, { type: "update", update })
      return true
    }
    case "ReceivedStructured":
      deliverFrom(ctx, msg.key, msg.notification.sessionId, { type: "structured", notification: msg.notification })
      return true
    case "ReceivedTask":
      deliverFrom(ctx, msg.key, msg.report.sessionId, { type: "background-task", report: msg.report })
      return true
    case "ReceivedSubagent":
      deliverFrom(ctx, msg.key, msg.report.sessionId, { type: "subagent", report: msg.report })
      return true
    case "TurnStarted":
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
      return true
    case "Unshown":
      deliverFrom(ctx, msg.key, msg.sessionId, { type: "notice", text: UNSHOWN_TEXT })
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
    default:
      return false
  }
}
