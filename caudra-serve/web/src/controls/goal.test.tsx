import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import {
  AUTOPILOT_CONTROL,
  AUTOPILOT_FEATURE,
  GOAL_CONTROL,
  GOAL_FEATURE,
  GOAL_STATE,
  GOAL_STATE_FEATURE,
  NO_GOAL_STATE,
  STALE_GOAL_REVISION,
  clearedText,
  goalStateChangedSchema,
  goalStateOf,
  type ActiveGoal,
  type GoalState,
} from "@/acp/controls"
import { GoalChip } from "#web/chat/chat-actions"
import { chatStory, DROPPED_CLOSE, given, selfReady, SELF } from "@/chat/machine/fixtures"
import { update } from "@/chat/machine/update"
import {
  AUTOPILOT_LABEL,
  AUTOPILOT_ON,
  CLEAR_GOAL_LABEL,
  DISMISS_GOAL_LABEL,
  ENGAGE_AUTOPILOT,
  GOAL_CONDITION_LABEL,
  GOAL_STATUS,
  IDLE_HINT,
  NEW_GOAL_LABEL,
  REPLACE_GOAL_LABEL,
  SET_BY_AUTOPILOT,
  SET_GOAL_LABEL,
  STOP_AUTOPILOT,
  VERDICTS,
  checksText,
  goalStatus,
  goalSummary,
  lastCheckText,
} from "@/controls/model"
import { CLEAR_GOAL_TITLE, GOAL_ACTIONS, setAtText } from "#web/controls/model"
import ControlsPanel from "#web/controls/panel"
import { controlsOf, StoreContext, type AppStore } from "@/store"
import { NO_CONTROLS } from "@/store/controls"
import { listing, opened, SESSION, until } from "#web/test/owner-agent"

const CONDITION = "The test suite passes"
const REPLACEMENT = "The release notes are written"
const REASON = "Two tests still fail."
const SET_AT_MS = 1_700_000_000_000
const MINUTE_MS = 60_000
const WORKTREE = "/proj"
const REPLACE_SUBMIT = "Replace goal"
const CANCEL = "Cancel"
const ACTIVE: ActiveGoal = {
  number: 2,
  condition: CONDITION,
  phase: "checking",
  evaluations: 3,
  lastVerdict: "not_met",
  lastReason: REASON,
  kickoffPending: false,
  setAtMs: SET_AT_MS,
}
const OWNED: GoalState = { revision: 4, goal: ACTIVE, autopilot: { engaged: true, ownsGoal: true } }
const YOURS: GoalState = { revision: 5, goal: ACTIVE, autopilot: { engaged: false, ownsGoal: false } }
const FINISHED: GoalState = { ...YOURS, goal: { ...ACTIVE, phase: "finished", lastVerdict: "met" } }
const ENGAGED: GoalState = { ...NO_GOAL_STATE, autopilot: { engaged: true, ownsGoal: false } }
const SYNCED = [GOAL_FEATURE, AUTOPILOT_FEATURE, GOAL_STATE_FEATURE]
const UNSYNCED = [GOAL_FEATURE, AUTOPILOT_FEATURE]
let root: Root | null = null
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

async function render(store: AppStore, node: ReactNode): Promise<HTMLElement> {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root!.render(<StoreContext value={store}>{node}</StoreContext>))
  return container
}

async function mounted(features: string[], goalState: GoalState | null): Promise<{ store: AppStore; agent: ReturnType<typeof listing> }> {
  const [store, agent] = await opened(listing(features))
  store.getState().patchControls(SESSION, { goalState })
  await render(store, <ControlsPanel sessionId={SESSION} close={() => undefined} />)
  return { store, agent }
}

async function chip(features: string[], goalState: GoalState, openControls: () => void = () => undefined): Promise<HTMLButtonElement | null> {
  const [store] = await opened(listing(features))
  store.getState().patchControls(SESSION, { goalState })
  const container = await render(store, <GoalChip sessionId={SESSION} openControls={openControls} />)
  return container.querySelector<HTMLButtonElement>('[data-testid="goal-chip"]')
}

const goalSection = () => document.querySelector('section[aria-label="Goal"]')!
const card = () => goalSection().querySelector('[data-testid="active-goal"]')
const status = () => card()?.querySelector('[data-testid="goal-status"]')?.textContent
const button = (name: string) => [...goalSection().querySelectorAll("button")].find((node) => (node.getAttribute("aria-label") ?? node.textContent) === name) ?? null
const buttons = () => [...goalSection().querySelectorAll("button")].map((node) => node.getAttribute("aria-label") ?? node.textContent)
const conditionField = () => goalSection().querySelector<HTMLInputElement>(`input[aria-label="${GOAL_CONDITION_LABEL}"]`)

async function type(text: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(conditionField(), text)
    conditionField()!.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function press(name: string) {
  await act(async () => button(name)!.click())
}

/** The labels of the goal's menu, which it opens. */
async function goalMenu(): Promise<string[]> {
  await act(async () => void button(GOAL_ACTIONS)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent ?? "")
}

async function choose(label: string) {
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === label)!
  await act(async () => {
    item.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))
    item.click()
  })
}

const dialogButton = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="alertdialog"] button')].find((node) => node.textContent === label)!

test("a goal state from a newer owner keeps its goal, reading an unknown phase or verdict as unknown", () => {
  const state = goalStateOf({ caudra: { goalState: { ...OWNED, goal: { ...ACTIVE, phase: "dreaming", lastVerdict: "maybe" } } } })
  expect(state?.goal).toMatchObject({ condition: CONDITION, phase: null, lastVerdict: null })
  expect(goalStatus(state!.goal!)).toBe(GOAL_STATUS.unknown)
})

test.each([
  ["no meta", undefined],
  ["no goal state", { caudra: {} }],
  ["no autopilot", { caudra: { goalState: { revision: 1, goal: null } } }],
  ["no revision", { caudra: { goalState: { goal: null, autopilot: OWNED.autopilot } } }],
  ["a goal without a condition", { caudra: { goalState: { ...OWNED, goal: { ...ACTIVE, condition: undefined } } } }],
])("%s reads as a session without goal state", (_, meta) => {
  expect(goalStateOf(meta)).toBeNull()
})

test("a goal state notification names its session", () => {
  expect(goalStateChangedSchema.safeParse(OWNED).success).toBe(false)
  expect(goalStateChangedSchema.safeParse({ ...OWNED, sessionId: SESSION }).success).toBe(true)
})

test.each([
  [{ phase: "running" }, GOAL_STATUS.running],
  [{ phase: "idle" }, GOAL_STATUS.idle],
  [{ phase: "checking" }, GOAL_STATUS.checking],
  [{ phase: "waiting", kickoffPending: true }, GOAL_STATUS.waitingForTurn],
  [{ phase: "waiting", kickoffPending: false, evaluations: 0 }, GOAL_STATUS.waitingForBackground],
  [{ phase: "waiting", kickoffPending: false }, GOAL_STATUS.waitingToCheck],
  [{ phase: "stalled" }, GOAL_STATUS.stalled],
  [{ phase: "finished", lastVerdict: "met" }, VERDICTS.met],
  [{ phase: "finished", lastVerdict: "impossible" }, VERDICTS.impossible],
  [{ phase: "finished", lastVerdict: null }, GOAL_STATUS.finished],
] as const)("a goal %p shows %p", (change, status) => {
  expect(goalStatus({ ...ACTIVE, ...change })).toBe(status)
})

test("a running goal's last check leads with its verdict, a finished one's with the reason alone", () => {
  expect(lastCheckText(ACTIVE)).toBe(`${VERDICTS.not_met}. ${REASON}`)
  expect(lastCheckText({ ...ACTIVE, phase: "finished", lastVerdict: "met" })).toBe(REASON)
  expect(lastCheckText({ ...ACTIVE, lastReason: null })).toBeNull()
  expect([0, 1, 3].map(checksText)).toEqual(["Not checked yet", "Checked once", "Checked 3 times"])
})

test.each([
  [0, "Set just now"],
  [MINUTE_MS - 1, "Set just now"],
  [5 * MINUTE_MS, "Set 5 minutes ago"],
  [3 * 60 * MINUTE_MS, "Set 3 hours ago"],
  [24 * 60 * MINUTE_MS, "Set yesterday"],
])("a goal set %p ms ago reads %p", (elapsed, text) => {
  expect(setAtText(SET_AT_MS, SET_AT_MS + elapsed)).toBe(text)
})

test.each([
  [{ cleared: CONDITION }, false, "Goal cleared."],
  [{ cleared: CONDITION }, true, "Goal result dismissed."],
  [{ cleared: null }, false, "There was no goal to clear."],
])("clearing %p, finished %p, says %p", (answer, finished, text) => {
  expect(clearedText(answer, finished)).toBe(text)
})

test("goal state comes from the session's meta, then from each notification, and a malformed one changes nothing", async () => {
  const agent = listing(SYNCED)
  agent.answers["session/new"] = { sessionId: SESSION, _meta: { caudra: { features: SYNCED, goalState: OWNED } } }
  const [store] = await opened(agent)
  const goalState = () => controlsOf(store.getState(), SESSION).goalState
  expect(goalState()).toEqual(OWNED)

  agent.push({ method: GOAL_STATE, params: { sessionId: SESSION, ...NO_GOAL_STATE, revision: OWNED.revision + 1 } })
  await until(() => goalState()?.goal === null)
  agent.push({ method: GOAL_STATE, params: { sessionId: SESSION, revision: YOURS.revision + 1, goal: CONDITION } })
  agent.push({ method: GOAL_STATE, params: { sessionId: SESSION, ...YOURS, revision: OWNED.revision + 2 } })
  await until(() => goalState()?.goal !== null)

  expect(goalState()).toEqual({ ...YOURS, revision: OWNED.revision + 2 })
})

test.each([
  ["meta after a later notification", "notification", "meta"],
  ["a notification after later meta", "meta", "notification"],
] as const)("%s leaves the later revision", async (_, first, second) => {
  const [store] = await opened(listing(SYNCED))
  const said = { meta: (state: GoalState) => store.getState().receiveSessionMeta(SESSION, { caudra: { features: SYNCED, goalState: state } }), notification: (state: GoalState) => store.getState().receiveGoalState(SESSION, state) }

  said[first](YOURS)
  said[second](OWNED)

  expect(controlsOf(store.getState(), SESSION).goalState).toEqual(YOURS)
})

test("a goal state held across a lost connection gives way to whatever the restarted owner reports", async () => {
  const [store] = await opened(listing(SYNCED))
  store.getState().receiveGoalState(SESSION, YOURS)
  store.getState().patchControls(SESSION, ({ goalState }) => ({ goalState: goalState && { ...goalState, revision: STALE_GOAL_REVISION } }))

  store.getState().receiveSessionMeta(SESSION, { caudra: { features: SYNCED, goalState: { ...FINISHED, revision: 0 } } })

  expect(controlsOf(store.getState(), SESSION).goalState).toEqual({ ...FINISHED, revision: 0 })
})

test("only the owner over the open channel changes a session's goal state, and closing or losing the session lets it go", () => {
  const start = given()
  const model = chatStory(start, ...selfReady())
  const channel = model.links[SELF].channel!
  const changed = { type: "GoalStateChanged", key: SELF, sessionId: SESSION, state: OWNED } as const
  expect(update(model, { ...changed, channel }, start.world).effects).toEqual([{ type: "SetGoalState", sessionId: SESSION, state: OWNED }])
  expect(update(model, { ...changed, channel: channel + 1 }, start.world).effects).toEqual([])

  const holding = { ...start.world, sessionControls: { [SESSION]: { ...NO_CONTROLS, goalState: OWNED } } }
  const closed = { type: "SessionClosed", key: SELF, channel, sessionId: SESSION, worktree: WORKTREE } as const
  expect(update(model, closed, holding).effects).toContainEqual({ type: "SetGoalState", sessionId: SESSION, state: null })
  expect(update(model, closed, start.world).effects).not.toContainEqual(expect.objectContaining({ type: "SetGoalState" }))

  const dropped = { type: "SocketClosed", key: SELF, channel, code: DROPPED_CLOSE } as const
  expect(update(model, dropped, holding).effects).toContainEqual({ type: "StaleGoalState", sessionId: SESSION })
})

test("with no goal, Controls offers one Set goal and autopilot off, which turned on pursues the typed condition", async () => {
  const { agent } = await mounted(SYNCED, NO_GOAL_STATE)
  agent.answers[AUTOPILOT_CONTROL] = { engaged: true, goal: { status: "pending" } }

  expect(button(SET_GOAL_LABEL)?.disabled).toBe(true)
  expect(buttons()).toEqual([SET_GOAL_LABEL, AUTOPILOT_LABEL])
  expect(button(AUTOPILOT_LABEL)?.getAttribute("aria-pressed")).toBe("false")
  await type(CONDITION)
  expect(button(SET_GOAL_LABEL)?.disabled).toBe(false)
  await press(AUTOPILOT_LABEL)

  expect(agent.requests(AUTOPILOT_CONTROL)).toEqual([{ sessionId: SESSION, request: { action: "engage", goal: CONDITION } }])
})

test("an active goal autopilot owns shows its condition, owner, status, checks, and last check, with Replace and Clear goal in its menu", async () => {
  await mounted(SYNCED, OWNED)

  expect(card()!.querySelector('[data-testid="goal-condition"]')?.textContent).toBe(CONDITION)
  expect(status()).toBe(GOAL_STATUS.checking)
  expect(card()!.textContent).toContain(SET_BY_AUTOPILOT)
  expect(card()!.textContent).toContain(checksText(ACTIVE.evaluations))
  expect(card()!.querySelector('[data-testid="goal-last-check"]')?.textContent).toBe(`${VERDICTS.not_met}. ${REASON}`)
  expect(card()!.querySelector("time")?.getAttribute("datetime")).toBe(new Date(SET_AT_MS).toISOString())
  expect(conditionField()).toBeNull()
  expect(buttons()).toEqual([GOAL_ACTIONS, AUTOPILOT_LABEL])
  expect(button(AUTOPILOT_LABEL)?.getAttribute("aria-pressed")).toBe("true")
  expect(await goalMenu()).toEqual([REPLACE_GOAL_LABEL, CLEAR_GOAL_LABEL])
})

test("Clear goal asks first, and only confirming clears the goal", async () => {
  const { agent } = await mounted(SYNCED, YOURS)
  agent.answers[GOAL_CONTROL] = { cleared: CONDITION }

  await goalMenu()
  await choose(CLEAR_GOAL_LABEL)
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(CLEAR_GOAL_TITLE)
  await act(async () => dialogButton(CANCEL).click())
  expect(agent.requests(GOAL_CONTROL)).toEqual([])
  await goalMenu()
  await choose(CLEAR_GOAL_LABEL)
  await act(async () => dialogButton(CLEAR_GOAL_LABEL).click())

  expect(agent.requests(GOAL_CONTROL)).toEqual([{ sessionId: SESSION, request: { action: "clear" } }])
})

test("a goal autopilot does not own names no owner, and an idle one says what starts it again", async () => {
  await mounted(SYNCED, { ...YOURS, goal: { ...ACTIVE, phase: "idle" } })

  expect(card()!.textContent).not.toContain(SET_BY_AUTOPILOT)
  expect(status()).toBe(GOAL_STATUS.idle)
  expect(card()!.querySelector("time")?.parentElement?.textContent).toContain(IDLE_HINT)
})

test("Replace opens the condition prefilled and sets the edited goal, and Cancel puts the actions back", async () => {
  const { agent } = await mounted(SYNCED, YOURS)
  agent.answers[GOAL_CONTROL] = { status: "pending" }

  await goalMenu()
  await choose(REPLACE_GOAL_LABEL)
  expect(conditionField()?.value).toBe(CONDITION)
  await press(CANCEL)
  expect(conditionField()).toBeNull()
  await goalMenu()
  await choose(REPLACE_GOAL_LABEL)
  await type(REPLACEMENT)
  await press(REPLACE_SUBMIT)

  expect(agent.requests(GOAL_CONTROL)).toEqual([{ sessionId: SESSION, request: { action: "set", condition: REPLACEMENT } }])
})

test("a finished goal stays as its result, with New goal in its menu opening an empty field and Dismiss clearing it", async () => {
  const { agent } = await mounted(SYNCED, FINISHED)
  agent.answers[GOAL_CONTROL] = { cleared: CONDITION }

  expect(status()).toBe(VERDICTS.met)
  expect(await goalMenu()).toEqual([NEW_GOAL_LABEL, DISMISS_GOAL_LABEL])
  await choose(NEW_GOAL_LABEL)
  expect(conditionField()?.value).toBe("")
  await press(CANCEL)
  await goalMenu()
  await choose(DISMISS_GOAL_LABEL)

  expect(agent.requests(GOAL_CONTROL)).toEqual([{ sessionId: SESSION, request: { action: "clear" } }])
  expect(goalSection().textContent).toContain(clearedText({ cleared: CONDITION }, true))
})

test("a goal state notification redraws open Controls", async () => {
  const { store } = await mounted(SYNCED, NO_GOAL_STATE)
  expect(card()).toBeNull()

  await act(async () => store.getState().receiveGoalState(SESSION, YOURS))

  expect(goalSection().querySelector('[data-testid="goal-condition"]')?.textContent).toBe(CONDITION)
})

test("without goal/state, Controls keeps Set goal, Clear goal, Engage and Stop autopilot, and shows what runtime events said", async () => {
  const { store, agent } = await mounted(UNSYNCED, OWNED)
  agent.answers[AUTOPILOT_CONTROL] = { engaged: false, goal: null }
  await act(async () => store.getState().receiveRuntime(SESSION, { type: "goal_evaluating" }))

  expect(card()).toBeNull()
  expect(buttons()).toEqual([SET_GOAL_LABEL, CLEAR_GOAL_LABEL, ENGAGE_AUTOPILOT, STOP_AUTOPILOT])
  expect(goalSection().textContent).toContain(controlsOf(store.getState(), SESSION).runtime.goal!)
  await press(STOP_AUTOPILOT)

  expect(agent.requests(AUTOPILOT_CONTROL)).toEqual([{ sessionId: SESSION, request: { action: "stop" } }])
})

test.each([
  ["a goal", YOURS, `Goal: ${CONDITION}. ${GOAL_STATUS.checking}`],
  ["a goal under autopilot", OWNED, `Goal: ${CONDITION}. ${GOAL_STATUS.checking}. ${AUTOPILOT_ON}`],
  ["autopilot alone", ENGAGED, AUTOPILOT_ON],
  ["autopilot beside a finished goal", { ...FINISHED, autopilot: ENGAGED.autopilot }, AUTOPILOT_ON],
])("the strip names %s and opens Controls", async (_, goalState, summary) => {
  let opens = 0
  const shown = (await chip(SYNCED, goalState, () => opens++))!

  expect(goalSummary(goalState)).toBe(summary)
  expect(shown.getAttribute("aria-label")).toBe(summary)
  await act(async () => shown.click())
  expect(opens).toBe(1)
})

test.each([
  ["no goal and autopilot off", SYNCED, NO_GOAL_STATE],
  ["a finished goal", SYNCED, FINISHED],
  ["a session without goal/state", UNSYNCED, YOURS],
])("the strip shows nothing for %s", async (_, features, goalState) => {
  expect(await chip(features, goalState)).toBeNull()
})
