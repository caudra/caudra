import { expect, test } from "bun:test"

import { backgroundAnswerText, offersBackground } from "@/chat/children/background"
import { BACKGROUND_FAILED, BACKGROUND_WHILE_STOPPING, CHILD_STATES, notRunningText } from "@/chat/children/words"
import { emptySession } from "@/chat/reducer"
import type { ChatSession, Subagent } from "@/chat/types"
import { BACKGROUND_FEATURE } from "@/orchestration/model"
import { NO_CONTROLS } from "@/store/controls"

const CHILD: Subagent = { id: "child", label: "Read", state: "working", tokens: null, activity: null, error: null }
const SESSION: ChatSession = { ...emptySession("parent", null), readiness: "ready", subagents: [CHILD] }

test("the owning session can withhold the host's background feature, and only its foreground child can move", () => {
  const state = { sessions: { parent: SESSION }, serverFeatures: [BACKGROUND_FEATURE], nodeChats: {}, sessionControls: {} }
  expect(offersBackground(state, SESSION.id, CHILD.id)).toBe(true)
  expect(offersBackground({ ...state, sessionControls: { parent: { ...NO_CONTROLS, features: [] } } }, SESSION.id, CHILD.id)).toBe(false)
  expect(offersBackground(state, SESSION.id, "other")).toBe(false)
  expect(offersBackground({ ...state, sessions: { parent: { ...SESSION, readiness: "loading" } } }, SESSION.id, CHILD.id)).toBe(false)
})

test("the move only says why it failed and distinguishes an unknown end from a stop", () => {
  expect(backgroundAnswerText({ outcome: "backgrounded" })).toBeNull()
  expect(backgroundAnswerText({ outcome: "cancelling" })).toBe(BACKGROUND_WHILE_STOPPING)
  expect(backgroundAnswerText({ outcome: "not_running", status: "cancelled" })).toBe(notRunningText(CHILD_STATES.stopped))
  expect(backgroundAnswerText({ outcome: "not_running", status: "running" })).toBe(BACKGROUND_FAILED)
})
