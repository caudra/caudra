import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { CANCEL_FEATURE } from "@/acp/controls"
import { chatStory, effects, given, message, model, says, SELF, selfReady, SESSION, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { itemsOf, STOPPED_TEXT } from "@/chat/reducer"
import type { Execution, ToolItem } from "@/chat/types"
import { NO_CONTROLS } from "@/store/controls"

const RUN = 1
const PROMPT = "p1"
const SHELL = "shell-1"
const READ = "read-1"
const EDIT = "edit-1"
const REFUSED = "The run had already ended."
const CANCELLING = { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [CANCEL_FEATURE], runId: RUN } } }

function call(toolCallId: string, status: "pending" | "in_progress" = "in_progress"): ChatStep {
  return says(SESSION, { sessionUpdate: "tool_call", toolCallId, title: toolCallId, status })
}

function settles(toolCallId: string, status: "completed" | "failed", caudra: Record<string, unknown> = {}): ChatStep {
  return says(SESSION, { sessionUpdate: "tool_call_update", toolCallId, status, _meta: { caudra } } as SessionUpdate)
}

const executions = (current: ChatModel): Record<string, Execution> =>
  Object.fromEntries(
    itemsOf(current.sessions[SESSION]!)
      .filter((item): item is ToolItem => item.type === "tool")
      .map((item) => [item.id, item.call.execution])
  )

function shows(expected: Record<string, Execution>): ChatStep {
  return model((current) => expect(executions(current)).toEqual(expected))
}

/** A turn with a shell call running, a read waiting its turn, and an edit already made. */
function working(): ChatStep[] {
  return [
    ...selfReady(),
    message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: PROMPT }),
    call(SHELL),
    call(READ, "pending"),
    call(EDIT),
    settles(EDIT, "completed"),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    shows({ [SHELL]: "running", [READ]: "queued", [EDIT]: "succeeded" }),
  ]
}

const turnEnds = (stopReason: string): ChatStep => message({ type: "TurnEnded", key: SELF, channel: 1, sessionId: SESSION, promptId: PROMPT, stopReason, error: null })

test("a stop shows its open calls as cancelling at once, then each as the server says it ended: cancelled, failed, or never said", () => {
  const final = chatStory(
    given({}, CANCELLING),
    ...working(),
    message({ type: "ClickedStop", sessionId: SESSION }),
    effects.expectExact([{ type: "CancelRun", key: SELF, channel: 1, sessionId: SESSION, runId: RUN }]),
    shows({ [SHELL]: "cancelling", [READ]: "cancelling", [EDIT]: "succeeded" }),
    settles(SHELL, "failed", { outcome: "cancelled" }),
    message({ type: "CancelAnswered", key: SELF, channel: 1, sessionId: SESSION, outcome: { status: "cancelled", runId: RUN } }),
    turnEnds("cancelled"),
    effects.ignore("EndRun", "ScheduleFlush"),
    shows({ [SHELL]: "cancelled", [READ]: "unknown", [EDIT]: "succeeded" })
  )

  const session = final.sessions[SESSION]!
  expect(session.openCalls).toEqual([])
  expect(session.turns.byId[session.turns.order.at(-1)!].state).toBe("cancelled")
  expect(itemsOf(session).at(-1)).toMatchObject({ type: "notice", text: STOPPED_TEXT })
})

test("a call that fails on its own is failed and says why, and is never shown as cancelled", () => {
  chatStory(
    given({}, CANCELLING),
    ...working(),
    settles(SHELL, "failed", { outcome: "timeout" }),
    settles(READ, "failed"),
    turnEnds("end_turn"),
    effects.ignore("EndRun", "ScheduleFlush"),
    shows({ [SHELL]: "failed", [READ]: "failed", [EDIT]: "succeeded" }),
    model((current) => {
      const [shell, read] = itemsOf(current.sessions[SESSION]!).filter((item): item is ToolItem => item.type === "tool")
      expect(shell.call.outcome).toBe("timeout")
      expect(read.call.outcome).toBeUndefined()
    })
  )
})

test("a turn that ends without a word about a call leaves it unknown, not cancelled and not failed", () => {
  chatStory(
    given({}, CANCELLING),
    ...working(),
    turnEnds("end_turn"),
    effects.expectExact([{ type: "EndRun", sessionId: SESSION }]),
    shows({ [SHELL]: "unknown", [READ]: "unknown", [EDIT]: "succeeded" }),
    settles(SHELL, "completed"),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    shows({ [SHELL]: "succeeded", [READ]: "unknown", [EDIT]: "succeeded" })
  )
})

test.each<[string, ChatStep]>([
  ["the server says it stopped nothing", message({ type: "CancelAnswered", key: SELF, channel: 1, sessionId: SESSION, outcome: { status: "idle" } })],
  ["the stop fails", message({ type: "CancelFailed", key: SELF, channel: 1, sessionId: SESSION, error: { message: REFUSED } })],
])("a stop takes its cancelling mark back when %s", (_, refusal) => {
  chatStory(
    given({}, CANCELLING),
    ...working(),
    message({ type: "ClickedStop", sessionId: SESSION }),
    effects.ignore("CancelRun"),
    shows({ [SHELL]: "cancelling", [READ]: "cancelling", [EDIT]: "succeeded" }),
    refusal,
    effects.none(),
    shows({ [SHELL]: "running", [READ]: "queued", [EDIT]: "succeeded" })
  )
})
