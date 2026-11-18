import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"

import { AUTOPILOT_FEATURE, GOAL_FEATURE, GOAL_STATE_FEATURE, LIVE_SWITCH_FEATURE, NO_GOAL_STATE, type ActiveGoal, type GoalState } from "@/acp/controls"
import { emptySession } from "@/chat/reducer"
import type { ChatSession } from "@/chat/types"
import {
  AUTOPILOT_LABEL,
  AUTOPILOT_STATES,
  AUTOPILOT_STOPPED_TEXT,
  CLEAR_GOAL_LABEL,
  GOAL_CONDITION_LABEL,
  GOAL_LABEL,
  SET_GOAL_LABEL,
  SETTINGS_NOTE,
  SWITCHED_TEXT,
  goalStatus,
  pendingModeText,
} from "@/controls/model"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { NO_CONTROLS } from "@/store/controls"
import { LIVE_NOTE } from "~/composer/option-sheet"
import { ComposerToolbar } from "~/composer/toolbar"
import { quietStore } from "~/test/quiet-store"
import { usageLabel } from "~/usage/gauge"

const SESSION = "s1"
const RUNNING = { promptId: null }
const CONDITION = "The test suite passes"
const REFUSED = "The session refused that model."
const GOAL_SET = "Goal set. A run started on it."
const GOAL_CLEARED = "Goal cleared."
const ENGAGED = "Autopilot engaged."
const OPTIONS: SessionConfigOption[] = [
  { id: "model", name: "Model", type: "select", currentValue: "fast", options: [{ value: "fast", name: "Fast model" }, { value: "deep", name: "Deep model" }] },
  { id: "effort", name: "Effort", type: "select", currentValue: "low", options: [{ value: "low", name: "Low" }, { value: "high", name: "High" }] },
  { id: "mode", name: "Mode", type: "select", currentValue: "build", options: [{ value: "build", name: "Build" }, { value: "plan", name: "Plan" }] },
  { id: "permissions", name: "Permissions", type: "select", currentValue: "ask", options: [{ value: "ask", name: "Ask" }, { value: "auto", name: "Auto" }] },
]
const GOAL: ActiveGoal = { number: 1, condition: CONDITION, phase: "running", evaluations: 0, lastVerdict: null, lastReason: null, kickoffPending: false, setAtMs: 0 }
const CHIPS = ["chip-model", "chip-effort", "chip-mode", "chip-permissions", "chip-goal", "chip-autopilot", "usage-chip"]

jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useIsFocused: () => true }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
afterEach(() => { jest.clearAllMocks() })

function setup({ options = OPTIONS, features = [] as string[], goalState = null as GoalState | null, turn = null as ChatSession["turn"], inForce = null as string | null } = {}) {
  const store = quietStore()
  const session: ChatSession = { ...emptySession(SESSION, null), readiness: "ready", configOptions: options, turn, inForce }
  store.setState({ sessions: { [SESSION]: session }, sessionControls: { [SESSION]: { ...NO_CONTROLS, features, goalState } } })
  return { store, session }
}

async function renderToolbar(store: AppStore, session: ChatSession, ready = true) {
  await render(
    <StoreContext value={store}>
      <ComposerToolbar session={session} ready={ready} />
    </StoreContext>
  )
}

test("a session that offers nothing shows no chips", async () => {
  const { store, session } = setup({ options: [] })
  await renderToolbar(store, session)
  for (const chip of CHIPS) expect(screen.queryByTestId(chip)).toBeNull()
})

test("each setting shows its current choice, and goal and autopilot show only with their features", async () => {
  const { store, session } = setup({ features: [GOAL_FEATURE, AUTOPILOT_FEATURE] })
  await renderToolbar(store, session)
  expect(screen.getByRole("button", { name: "Model: Fast model" })).toHaveTextContent("Fast model")
  expect(screen.getByRole("button", { name: "Effort: Low" })).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: "Mode: Build" })).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: "Permissions: Ask" })).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: GOAL_LABEL })).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: AUTOPILOT_LABEL })).toBeOnTheScreen()
})

test("a session that is not ready keeps its chips disabled", async () => {
  const { store, session } = setup()
  await renderToolbar(store, session, false)
  expect(screen.getByTestId("chip-model")).toBeDisabled()
})

test.each([
  ["model", "Model: Fast model", "Deep model", "deep"],
  ["effort", "Effort: Low", "High", "high"],
  ["mode", "Mode: Build", "Plan", "plan"],
  ["permissions", "Permissions: Ask", "Auto", "auto"],
])("picking a %s sets that option for the next prompt and closes the sheet", async (id, chip, choice, value) => {
  const { store, session } = setup()
  const setOption = jest.fn<AppState["setOption"]>(async () => {})
  store.setState({ setOption })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByRole("button", { name: chip }))
  expect(screen.getByText(SETTINGS_NOTE)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("radio", { name: choice }))
  expect(setOption).toHaveBeenCalledWith(SESSION, id, value)
  expect(screen.queryByTestId(`sheet-${id}`)).toBeNull()
})

test("a refused setting keeps the sheet open with the server's reason", async () => {
  const { store, session } = setup()
  store.setState({ setOption: async () => store.setState({ chatError: REFUSED }) })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-model"))
  await fireEvent.press(screen.getByRole("radio", { name: "Deep model" }))
  expect(screen.getByRole("alert")).toHaveTextContent(REFUSED)
  expect(screen.getByTestId("sheet-model")).toBeOnTheScreen()
})

test("while a run goes on, an effort pick also switches the run where the session can", async () => {
  const { store, session } = setup({ features: [LIVE_SWITCH_FEATURE], turn: RUNNING })
  const setOption = jest.fn<AppState["setOption"]>(async () => {})
  const liveSwitch = jest.fn<AppState["liveSwitch"]>(async () => {})
  store.setState({ setOption, liveSwitch })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-effort"))
  expect(screen.getByText(LIVE_NOTE)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("radio", { name: "High" }))
  expect(setOption).toHaveBeenCalledWith(SESSION, "effort", "high")
  expect(liveSwitch).toHaveBeenCalledWith(SESSION, { thinking: "high" })
  expect(screen.getByText(SWITCHED_TEXT)).toBeOnTheScreen()
})

test("a mode switch that waits for the run says which mode is in force", async () => {
  const { store, session } = setup({ options: [{ ...OPTIONS[2]!, currentValue: "plan" } as SessionConfigOption], inForce: "build", turn: RUNNING })
  await renderToolbar(store, session)
  expect(screen.getByTestId("mode-pending")).toHaveTextContent(pendingModeText({ selected: "Plan", inForce: "Build" }))
})

test("a goal is set from its sheet, and the owner's answer shows", async () => {
  const { store, session } = setup({ options: [], features: [GOAL_FEATURE, GOAL_STATE_FEATURE] })
  const setGoal = jest.fn<AppState["setGoal"]>(async () => GOAL_SET)
  store.setState({ setGoal })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-goal"))
  await fireEvent.changeText(screen.getByLabelText(GOAL_CONDITION_LABEL), CONDITION)
  await fireEvent.press(screen.getByRole("button", { name: SET_GOAL_LABEL }))
  expect(setGoal).toHaveBeenCalledWith(SESSION, CONDITION)
  expect(screen.getByText(GOAL_SET)).toBeOnTheScreen()
})

test("an active goal shows on its chip and clears from the sheet", async () => {
  const { store, session } = setup({ options: [], features: [GOAL_FEATURE, GOAL_STATE_FEATURE], goalState: { ...NO_GOAL_STATE, goal: GOAL } })
  const clearGoal = jest.fn<AppState["clearGoal"]>(async () => GOAL_CLEARED)
  store.setState({ clearGoal })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-goal"))
  expect(screen.getByTestId("goal-condition")).toHaveTextContent(CONDITION)
  expect(screen.getByTestId("goal-status")).toHaveTextContent(goalStatus(GOAL))
  await fireEvent.press(screen.getByRole("button", { name: CLEAR_GOAL_LABEL }))
  expect(clearGoal).toHaveBeenCalledWith(SESSION)
  expect(screen.getByText(GOAL_CLEARED)).toBeOnTheScreen()
})

test("a refused goal shows the owner's reason", async () => {
  const { store, session } = setup({ options: [], features: [GOAL_FEATURE] })
  store.setState({ setGoal: async () => { throw new Error(REFUSED) } })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-goal"))
  await fireEvent.changeText(screen.getByLabelText(GOAL_CONDITION_LABEL), CONDITION)
  await fireEvent.press(screen.getByRole("button", { name: SET_GOAL_LABEL }))
  expect(screen.getByRole("alert")).toHaveTextContent(REFUSED)
})

test("autopilot engages with the typed goal and stops from the same switch", async () => {
  const { store, session } = setup({ options: [], features: [GOAL_FEATURE, AUTOPILOT_FEATURE, GOAL_STATE_FEATURE] })
  const engageAutopilot = jest.fn<AppState["engageAutopilot"]>(async () => ENGAGED)
  const stopAutopilot = jest.fn<AppState["stopAutopilot"]>(async () => {})
  store.setState({ engageAutopilot, stopAutopilot })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByRole("button", { name: `${AUTOPILOT_LABEL} ${AUTOPILOT_STATES.off}` }))
  await fireEvent.changeText(screen.getByLabelText(GOAL_CONDITION_LABEL), CONDITION)
  await fireEvent.press(screen.getByRole("switch", { name: AUTOPILOT_LABEL }))
  expect(engageAutopilot).toHaveBeenCalledWith(SESSION, CONDITION)
  expect(screen.getByText(ENGAGED)).toBeOnTheScreen()

  await fireEvent.press(screen.getByLabelText("Close"))
  await act(async () => {
    store.setState({ sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [AUTOPILOT_FEATURE, GOAL_STATE_FEATURE], goalState: { ...NO_GOAL_STATE, autopilot: { engaged: true, ownsGoal: false } } } } })
  })
  await fireEvent.press(screen.getByRole("button", { name: `${AUTOPILOT_LABEL} ${AUTOPILOT_STATES.on}` }))
  await fireEvent.press(screen.getByRole("switch", { name: AUTOPILOT_LABEL }))
  expect(stopAutopilot).toHaveBeenCalledWith(SESSION)
  expect(screen.getByText(AUTOPILOT_STOPPED_TEXT)).toBeOnTheScreen()
})

test("the usage chip shows how full the context is and opens Usage", async () => {
  const { store, session } = setup({ options: [] })
  store.setState({ sessions: { [SESSION]: { ...session, usage: { used: 50_000, size: 200_000 } } } })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByRole("button", { name: usageLabel(25, null) }))
  expect(router.push).toHaveBeenCalledWith({ pathname: "/usage", params: { session: SESSION } })
})
