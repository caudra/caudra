import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { createElement, type ReactElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { BTW_ASK, BTW_CANCEL, BTW_ENDED, btwAskSchema } from "@/acp/btw"
import { itemsOf } from "@/chat/reducer"
import { GOAL_CONTROL, LIVE_SWITCH, SESSION_REVERT } from "@/acp/controls"
import { DENSITY_GROUP } from "#web/chat/density"
import { fromText, PromptAttribution } from "#web/composer/prompt-actions"
import { ENGAGE_AUTOPILOT, GOAL_CONDITION_LABEL } from "@/controls/model"
import ControlsPanel from "#web/controls/panel"
import { ForkWarning } from "#web/sessions/fork-button"
import { StoreContext, type AppStore } from "@/store"
import type { BtwAskOptions } from "@/store/btw"
import {
  ADOPTION_DOES_NOT_ADVERTISE_A_FORK_WITHOUT_OWNER_HANDOFF,
  HEADLESS_SESSION_FEATURES_EXCLUDE_CONTROLS_ITS_GATE_REFUSES,
  listing,
  opened,
  PHONE,
  SESSION,
  until,
} from "#web/test/owner-agent"

const TASK_ID = "native-task"
const RUN_ID = 17
const MODEL = "anthropic/claude-sonnet"
const QUESTION = "what does the retry loop back off to?"
const ANSWER = "Thirty seconds, doubling from one."
const PROMPT_ID = "m4"
const FORM = "About: 1/1 · Region\nWhich region?\n(single answer)\n- eu\n- us"
const REFUSED_GOALS_KEEP_THE_OWNERS_REASON = { status: "refused", reason: "held", detail: null }
const AN_ADOPTED_TASK_ASIDE_PRESERVES_ITS_TARGET_AND_FINAL_ANSWER = {
  asked: { asideId: String(RUN_ID), runId: RUN_ID },
  ended: { sessionId: SESSION, asideId: String(RUN_ID), outcome: "answered", answer: ANSWER },
}
const SESSION_FORK = "session/fork"
const SESSION_LOAD = "session/load"
const CHILD = "child-1"
const FORK_DRAFT = "try the release again"
const FORK_WARNING = "The child shares the working tree with its parent."
const FORK_ADOPTED_OFFER = { draft: [{ type: "text", text: FORK_DRAFT }], warning: FORK_WARNING, loadRequired: true }
const TUI_ONLY_SECTIONS = ["Goal", "Model and effort", "Undo the last revert"]
const ADOPTED_SECTIONS = [...TUI_ONLY_SECTIONS, GOAL_CONDITION_LABEL, ENGAGE_AUTOPILOT, "Automations"]

function adopted() {
  return opened(listing(ADOPTION_DOES_NOT_ADVERTISE_A_FORK_WITHOUT_OWNER_HANDOFF))
}

function rendered(store: AppStore, element: ReactElement): string {
  store.getInitialState = store.getState
  return renderToStaticMarkup(createElement(StoreContext.Provider, { value: store }, element))
}

test("a headless session offers its view settings and none of the native controls", async () => {
  const [store] = await opened(listing(HEADLESS_SESSION_FEATURES_EXCLUDE_CONTROLS_ITS_GATE_REFUSES))

  const panel = rendered(store, createElement(ControlsPanel, { sessionId: SESSION, close: () => undefined }))
  expect(panel).toContain(DENSITY_GROUP)
  for (const section of ADOPTED_SECTIONS) expect(panel).not.toContain(section)
})

test("an adopted session offers each control it lists, and retry only while a retry waits", async () => {
  const [store, agent] = await adopted()
  const panel = () => rendered(store, createElement(ControlsPanel, { sessionId: SESSION, close: () => undefined }))

  for (const section of ADOPTED_SECTIONS) expect(panel()).toContain(section)
  expect(panel()).not.toContain("Retry now")
  agent.push({ method: "_caudra/event", params: { sessionId: SESSION, event: { type: "retry", attempt: 2, message: "overloaded", delay_ms: 4000 } } })
  await until(() => store.getState().sessionControls[SESSION]?.runtime.retry !== null)

  expect(panel()).toContain("Attempt 2 failed: overloaded. Trying again in 4s.")
})

test("a goal the owner refuses says why", async () => {
  const [store, agent] = await adopted()
  agent.answers[GOAL_CONTROL] = REFUSED_GOALS_KEEP_THE_OWNERS_REASON

  expect(await store.getState().setGoal(SESSION, "ship it")).toBe("Goal refused: prompts are held.")
  expect(agent.requests(GOAL_CONTROL)).toEqual([{ sessionId: SESSION, request: { action: "set", condition: "ship it" } }])
})

test("a revert sends its anchor and returns the outcome status", async () => {
  const [store, agent] = await adopted()
  agent.answers[SESSION_REVERT] = { status: "preview" }

  const at = { messageId: PROMPT_ID, role: "user" } as const
  expect(await store.getState().revert(SESSION, at, "files")).toBe("preview")
  expect(agent.requests(SESSION_REVERT)).toEqual([{ sessionId: SESSION, at, mode: "files" }])
})

test("a live switch keeps the task it targets", async () => {
  const [store, agent] = await adopted()
  agent.answers[LIVE_SWITCH] = {}

  await store.getState().liveSwitch(SESSION, { taskId: TASK_ID, model: MODEL })

  expect(agent.requests(LIVE_SWITCH)).toEqual([{ sessionId: SESSION, taskId: TASK_ID, model: MODEL }])
})

test("a native fork opens and loads its child, with the owner's draft in its composer and its warning shown", async () => {
  const [store, agent] = await adopted()
  agent.answers[SESSION_FORK] = { sessionId: CHILD, _meta: { caudra: { features: ADOPTION_DOES_NOT_ADVERTISE_A_FORK_WITHOUT_OWNER_HANDOFF, fork: FORK_ADOPTED_OFFER } } }

  await store.getState().forkSession(SESSION)
  await until(() => store.getState().sessions[CHILD]?.readiness === "ready")

  expect(store.getState().activeSessionId).toBe(CHILD)
  expect(agent.requests(SESSION_LOAD)).toContainEqual(expect.objectContaining({ sessionId: CHILD }))
  expect(store.getState().drafts[CHILD]?.text).toBe(FORK_DRAFT)
  expect(rendered(store, createElement(ForkWarning, { sessionId: CHILD }))).toContain(FORK_WARNING)
})

test("a prompt another controller sent shows who sent it", async () => {
  const [store, agent] = await adopted()

  agent.push({
    method: "session/update",
    params: {
      sessionId: SESSION,
      update: { sessionUpdate: "user_message_chunk", messageId: PROMPT_ID, content: { type: "text", text: QUESTION } },
      _meta: { caudra: { controller: { id: "c1", label: PHONE } } },
    },
  })
  await until(() => store.getState().attributions[SESSION] !== undefined)

  expect(rendered(store, createElement(PromptAttribution, { sessionId: SESSION, messageKey: `user:${PROMPT_ID}` }))).toContain(fromText(PHONE))
})

test("a side question about a task names its run when stopped and shows the final answer", async () => {
  const [store, agent] = await adopted()
  agent.answers[BTW_ASK] = AN_ADOPTED_TASK_ASIDE_PRESERVES_ITS_TARGET_AND_FINAL_ANSWER.asked
  agent.answers[BTW_CANCEL] = { cancelled: false }

  await store.getState().askBtw(SESSION, QUESTION, TASK_ID)
  await store.getState().stopBtw(SESSION)
  agent.push({ method: BTW_ENDED, params: AN_ADOPTED_TASK_ASIDE_PRESERVES_ITS_TARGET_AND_FINAL_ANSWER.ended })
  await until(() => store.getState().btwThreads[SESSION]?.exchanges[0]?.outcome === "answered")

  expect(agent.requests(BTW_ASK)).toEqual([{ sessionId: SESSION, question: QUESTION, taskId: TASK_ID }])
  expect(agent.requests(BTW_CANCEL)).toEqual([{ sessionId: SESSION, runId: RUN_ID }])
  const [exchange] = store.getState().btwThreads[SESSION].exchanges
  expect(exchange).toMatchObject({
    taskId: TASK_ID,
    runId: RUN_ID,
  })
  expect(itemsOf(exchange.answer)).toMatchObject([{ role: "agent", text: ANSWER }])
})

test.each(["", "the retry loop"])("a catch-up sends an empty question and optional focus: %p", async (focus) => {
  const [store, agent] = await adopted()
  agent.answers[BTW_ASK] = AN_ADOPTED_TASK_ASIDE_PRESERVES_ITS_TARGET_AND_FINAL_ANSWER.asked
  await store.getState().askBtw(SESSION, "", undefined, undefined, { catchUp: focus })
  expect(agent.requests(BTW_ASK)).toEqual([{ sessionId: SESSION, question: "", catchUp: focus ? { focus } : {} }])
})

test("a side question about a form sends the form, and leaves a new thread to the next question", async () => {
  const [store, agent] = await adopted()
  agent.answers[BTW_ASK] = AN_ADOPTED_TASK_ASIDE_PRESERVES_ITS_TARGET_AND_FINAL_ANSWER.asked

  store.getState().receiveBtw(SESSION, { type: "new-thread" })
  await store.getState().askBtw(SESSION, QUESTION, undefined, FORM)

  expect(agent.requests(BTW_ASK)).toEqual([{ sessionId: SESSION, question: QUESTION, clarify: { context: FORM } }])
  expect(store.getState().btwThreads[SESSION]).toMatchObject({ fresh: true, exchanges: [{ clarifying: true }] })
})

test.each<[string, BtwAskOptions, string | undefined]>([
  ["btw-summarize.json", { summarize: "chat" }, undefined],
  ["btw-refine.json", { summarize: "plan" }, undefined],
  ["btw-suggest.json", { suggest: [{ labels: ["eu", "us"], multiple: false, typed: false }], requestId: 7 }, FORM],
])("a summary sends what %s holds, alone and never in a new thread", async (fixture, options, about) => {
  const [store, agent] = await adopted()
  agent.answers[BTW_ASK] = AN_ADOPTED_TASK_ASIDE_PRESERVES_ITS_TARGET_AND_FINAL_ANSWER.asked
  const { newThread: _, ...expected } = btwAskSchema.parse(JSON.parse(readFileSync(new URL(`../chat/fixtures/acp/${fixture}`, import.meta.url), "utf8")))

  store.getState().receiveBtw(SESSION, { type: "new-thread" })
  await store.getState().askBtw(SESSION, QUESTION, undefined, about, options)

  expect(agent.requests(BTW_ASK)).toEqual([{ ...expected, sessionId: SESSION }])
})
