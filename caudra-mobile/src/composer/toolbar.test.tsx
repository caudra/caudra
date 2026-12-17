import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { router } from "expo-router"
import { BTW_FEATURE } from "@/acp/btw"
import { SIDE_QUESTION } from "@/btw/words"

import {
  AUTOPILOT_FEATURE,
  GOAL_FEATURE,
  GOAL_STATE_FEATURE,
  LIVE_SWITCH_FEATURE,
  NO_GOAL_STATE,
  OPTION_APPLIED,
  type ActiveGoal,
  type GoalState,
  type OptionOutcome,
} from "@/acp/controls"
import { emptySession } from "@/chat/reducer"
import type { ChatSession } from "@/chat/types"
import {
  AUTOPILOT_LABEL,
  AUTOPILOT_STATES,
  AUTOPILOT_STOPPED_TEXT,
  CANCEL_LABEL,
  CLEAR_GOAL_LABEL,
  DISMISS_GOAL_LABEL,
  GOAL_CONDITION_LABEL,
  GOAL_LABEL,
  NEW_GOAL_LABEL,
  REPLACE_GOAL_LABEL,
  REPLACE_GOAL_SUBMIT,
  SET_GOAL_LABEL,
  SETTINGS_NOTE,
  SWITCH_NOW,
  SWITCHED_TEXT,
  VERDICTS,
  goalStatus,
  pendingModeText,
} from "@/controls/model"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { NO_CONTROLS } from "@/store/controls"
import { LIVE_NOTE, OPTION_UNAVAILABLE_TEXT, PICKED_LIVE_TEXT } from "~/composer/option-sheet"
import { ComposerToolbar } from "~/composer/toolbar"
import { quietStore } from "~/test/quiet-store"
import { usageLabel } from "~/usage/gauge"

const SESSION = "s1"
const RUNNING = { promptId: null }
const CONDITION = "The test suite passes"
const NEW_CONDITION = "The linter passes"
const REFUSED = "The session refused that model."
const UNRELATED = "Another session lost its connection."
const GOAL_SET = "Goal set. A run started on it."
const GOAL_CLEARED = "Goal cleared."
const ENGAGED = "Autopilot engaged."
const HELD = "held"
const LONG_PREFIX = "Provider frontier reasoning model with a very long shared name"
const LONG_FAST = `${LONG_PREFIX}, fast`
const LONG_DEEP = `${LONG_PREFIX}, deep`
const GROUP_HEADING = "Hosted"
const LOCAL_HEADING = "Local"
const REFUSAL: OptionOutcome = { status: "refused", reason: REFUSED }
const OPTIONS: SessionConfigOption[] = [
  { id: "model", name: "Model", type: "select", currentValue: "fast", options: [{ value: "fast", name: "Fast model" }, { value: "deep", name: "Deep model" }] },
  { id: "effort", name: "Effort", type: "select", currentValue: "low", options: [{ value: "low", name: "Low" }, { value: "high", name: "High" }] },
  { id: "mode", name: "Mode", type: "select", currentValue: "build", options: [{ value: "build", name: "Build" }, { value: "plan", name: "Plan" }] },
  { id: "permissions", name: "Permissions", type: "select", currentValue: "ask", options: [{ value: "ask", name: "Ask" }, { value: "auto", name: "Auto" }] },
]
const GOAL: ActiveGoal = { number: 1, condition: CONDITION, phase: "running", evaluations: 0, lastVerdict: null, lastReason: null, kickoffPending: false, setAtMs: 0 }
const MET: ActiveGoal = { ...GOAL, phase: "finished", evaluations: 1, lastVerdict: "met" }
const CHIPS = ["chip-model", "chip-effort", "chip-mode", "chip-permissions", "chip-goal", "chip-autopilot", "usage-chip"]
const SETTING_CHIPS = CHIPS.filter((chip) => chip !== "usage-chip")
const GOAL_FEATURES = [GOAL_FEATURE, GOAL_STATE_FEATURE]

jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useIsFocused: () => true }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
afterEach(() => { jest.clearAllMocks() })

function setup({ options = OPTIONS, features = [] as string[], goalState = null as GoalState | null, turn = null as ChatSession["turn"], inForce = null as string | null } = {}) {
  const store = quietStore()
  const session: ChatSession = { ...emptySession(SESSION, null), readiness: "ready", configOptions: options, turn, inForce }
  store.setState({ chatConnection: "open", sessions: { [SESSION]: session }, sessionControls: { [SESSION]: { ...NO_CONTROLS, features, goalState } } })
  return { store, session }
}

function toolbar(store: AppStore, session: ChatSession, ready = true, settings = true) {
  return (
    <StoreContext value={store}>
      <ComposerToolbar session={session} ready={ready} settings={settings} />
    </StoreContext>
  )
}

async function renderToolbar(store: AppStore, session: ChatSession, ready = true, settings = true) {
  return render(toolbar(store, session, ready, settings))
}

function answering(outcome: OptionOutcome) {
  return jest.fn<AppState["setOption"]>(async () => outcome)
}

test("side questions open directly from the toolbar without sending a prompt", async () => {
  const { store, session } = setup({ features: [BTW_FEATURE] })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByLabelText(SIDE_QUESTION))
  expect(store.getState().btwOpen).toBe(session.id)
  expect(store.getState().btwThreads[session.id]).toBeUndefined()
})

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

test("two long model names that share a prefix show whole on the chip and in the sheet", async () => {
  const model: SessionConfigOption = { ...OPTIONS[0]!, options: [{ value: "fast", name: LONG_FAST }, { value: "deep", name: LONG_DEEP }] } as SessionConfigOption
  const { store, session } = setup({ options: [model] })
  await renderToolbar(store, session)
  expect(screen.getByText(LONG_FAST)).not.toHaveProp("numberOfLines", 1)
  await fireEvent.press(screen.getByRole("button", { name: `Model: ${LONG_FAST}` }))
  expect(screen.getByRole("radio", { name: LONG_FAST })).toBeOnTheScreen()
  expect(screen.getByRole("radio", { name: LONG_DEEP })).toBeOnTheScreen()
})

test("a session that is not ready keeps its chips disabled", async () => {
  const { store, session } = setup()
  await renderToolbar(store, session, false)
  expect(screen.getByTestId("chip-model")).toBeDisabled()
})

test("a held or closed chat hides its settings but keeps its usage", async () => {
  const { store, session } = setup({ features: [GOAL_FEATURE, AUTOPILOT_FEATURE] })
  store.setState({ sessions: { [SESSION]: { ...session, usage: { used: 50_000, size: 200_000 } } } })
  await renderToolbar(store, session, false, false)
  for (const chip of SETTING_CHIPS) expect(screen.queryByTestId(chip)).toBeNull()
  expect(screen.getByRole("button", { name: usageLabel(25, null) })).toBeOnTheScreen()
})

test.each([
  ["model", "Model: Fast model", "Deep model", "deep"],
  ["effort", "Effort: Low", "High", "high"],
  ["mode", "Mode: Build", "Plan", "plan"],
  ["permissions", "Permissions: Ask", "Auto", "auto"],
])("picking a %s sets that option for the next prompt and closes the sheet", async (id, chip, choice, value) => {
  const { store, session } = setup()
  const setOption = answering(OPTION_APPLIED)
  store.setState({ setOption })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByRole("button", { name: chip }))
  expect(screen.getByText(SETTINGS_NOTE)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("radio", { name: choice }))
  expect(setOption).toHaveBeenCalledWith(SESSION, id, value)
  expect(screen.queryByTestId(`sheet-${id}`)).toBeNull()
})

test("grouped choices sit in one radio group under their headings", async () => {
  const grouped = {
    ...OPTIONS[0]!,
    options: [
      { group: "hosted", name: GROUP_HEADING, options: [{ value: "fast", name: "Fast model" }] },
      { group: "local", name: LOCAL_HEADING, options: [{ value: "deep", name: "Deep model" }] },
    ],
  } as SessionConfigOption
  const { store, session } = setup({ options: [grouped] })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-model"))
  const group = screen.getByTestId("option-choices")
  expect(group).toHaveProp("accessibilityRole", "radiogroup")
  for (const heading of [GROUP_HEADING, LOCAL_HEADING]) expect(within(group).getByRole("header", { name: heading })).toBeOnTheScreen()
  for (const choice of ["Fast model", "Deep model"]) expect(within(group).getByRole("radio", { name: choice })).toBeOnTheScreen()
})

test("the same refusal twice keeps the sheet open with the session's reason each time", async () => {
  const { store, session } = setup()
  const setOption = answering(REFUSAL)
  store.setState({ setOption })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-model"))
  for (const attempt of [1, 2]) {
    await fireEvent.press(screen.getByRole("radio", { name: "Deep model" }))
    expect(setOption).toHaveBeenCalledTimes(attempt)
    expect(screen.getByRole("alert")).toHaveTextContent(REFUSED)
    expect(screen.getByTestId("sheet-model")).toBeOnTheScreen()
  }
})

test("an unrelated chat error while a pick applies does not keep the sheet open", async () => {
  const { store, session } = setup()
  store.setState({
    setOption: async () => {
      store.setState({ chatError: UNRELATED })
      return OPTION_APPLIED
    },
  })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-model"))
  await fireEvent.press(screen.getByRole("radio", { name: "Deep model" }))
  expect(screen.queryByTestId("sheet-model")).toBeNull()
  expect(screen.queryByRole("alert")).toBeNull()
})

test("a session that stops being ready after the sheet opened answers unavailable, then disables the choices", async () => {
  const { store, session } = setup()
  const view = await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-model"))
  await act(async () => {
    store.setState({ sessions: { [SESSION]: { ...session, readiness: HELD } } })
  })
  await fireEvent.press(screen.getByRole("radio", { name: "Deep model" }))
  expect(screen.getByRole("alert")).toHaveTextContent(OPTION_UNAVAILABLE_TEXT)
  expect(screen.getByTestId("sheet-model")).toBeOnTheScreen()
  await view.rerender(toolbar(store, session, false))
  expect(screen.getByRole("radio", { name: "Deep model" })).toBeDisabled()
})

test("while a run goes on, a pick keeps the sheet open with the pick checked and never switches the run", async () => {
  const { store, session } = setup({ features: [LIVE_SWITCH_FEATURE], turn: RUNNING })
  const setOption = answering(OPTION_APPLIED)
  const liveSwitch = jest.fn<AppState["liveSwitch"]>(async () => {})
  store.setState({ setOption, liveSwitch })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-effort"))
  expect(screen.getByText(LIVE_NOTE)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("radio", { name: "High" }))
  expect(setOption).toHaveBeenCalledWith(SESSION, "effort", "high")
  expect(liveSwitch).not.toHaveBeenCalled()
  expect(screen.getByTestId("sheet-effort")).toBeOnTheScreen()
  expect(screen.getByRole("radio", { name: "High" })).toBeChecked()
  expect(screen.getByText(PICKED_LIVE_TEXT)).toBeOnTheScreen()
})

test("Switch now after a pick moves the running turn to the picked effort", async () => {
  const { store, session } = setup({ features: [LIVE_SWITCH_FEATURE], turn: RUNNING })
  const liveSwitch = jest.fn<AppState["liveSwitch"]>(async () => {})
  store.setState({ setOption: answering(OPTION_APPLIED), liveSwitch })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-effort"))
  await fireEvent.press(screen.getByRole("radio", { name: "High" }))
  await fireEvent.press(screen.getByRole("button", { name: SWITCH_NOW }))
  expect(liveSwitch).toHaveBeenCalledWith(SESSION, { thinking: "high" })
  expect(screen.getByText(SWITCHED_TEXT)).toBeOnTheScreen()
})

test.each([
  ["an effort pick with no run going on", "effort", "High", null],
  ["a mode pick during a run, which Switch now cannot move", "mode", "Plan", RUNNING],
])("%s closes the sheet", async (_, id, choice, turn) => {
  const { store, session } = setup({ features: [LIVE_SWITCH_FEATURE], turn })
  store.setState({ setOption: answering(OPTION_APPLIED) })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId(`chip-${id}`))
  await fireEvent.press(screen.getByRole("radio", { name: choice }))
  expect(screen.queryByTestId(`sheet-${id}`)).toBeNull()
})

test.each([
  ["no run goes on", [LIVE_SWITCH_FEATURE], null],
  ["the session cannot switch a run", [], RUNNING],
])("Switch now is not offered when %s", async (_, features, turn) => {
  const { store, session } = setup({ features, turn })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-model"))
  expect(screen.queryByRole("button", { name: SWITCH_NOW })).toBeNull()
  expect(screen.getByText(SETTINGS_NOTE)).toBeOnTheScreen()
})

test("a mode switch that waits for the run says which mode is in force", async () => {
  const { store, session } = setup({ options: [{ ...OPTIONS[2]!, currentValue: "plan" } as SessionConfigOption], inForce: "build", turn: RUNNING })
  await renderToolbar(store, session)
  expect(screen.getByTestId("mode-pending")).toHaveTextContent(pendingModeText({ selected: "Plan", inForce: "Build" }))
})

test("a goal is set from its sheet, and the owner's answer shows", async () => {
  const { store, session } = setup({ options: [], features: GOAL_FEATURES })
  const setGoal = jest.fn<AppState["setGoal"]>(async () => GOAL_SET)
  store.setState({ setGoal })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-goal"))
  await fireEvent.changeText(screen.getByLabelText(GOAL_CONDITION_LABEL), CONDITION)
  await fireEvent.press(screen.getByRole("button", { name: SET_GOAL_LABEL }))
  expect(setGoal).toHaveBeenCalledWith(SESSION, CONDITION)
  expect(screen.getByText(GOAL_SET)).toBeOnTheScreen()
})

test("an active goal names itself on its chip and clears from the sheet", async () => {
  const { store, session } = setup({ options: [], features: GOAL_FEATURES, goalState: { ...NO_GOAL_STATE, goal: GOAL } })
  const clearGoal = jest.fn<AppState["clearGoal"]>(async () => GOAL_CLEARED)
  store.setState({ clearGoal })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByRole("button", { name: `${GOAL_LABEL}: ${CONDITION} · ${goalStatus(GOAL)}` }))
  expect(screen.getByTestId("goal-condition")).toHaveTextContent(CONDITION)
  expect(screen.getByTestId("goal-status")).toHaveTextContent(goalStatus(GOAL))
  await fireEvent.press(screen.getByRole("button", { name: CLEAR_GOAL_LABEL }))
  expect(clearGoal).toHaveBeenCalledWith(SESSION)
  expect(screen.getByText(GOAL_CLEARED)).toBeOnTheScreen()
})

test("with autopilot on and no goal, the goal chip still says Goal", async () => {
  const { store, session } = setup({ options: [], features: GOAL_FEATURES, goalState: { ...NO_GOAL_STATE, autopilot: { engaged: true, ownsGoal: false } } })
  await renderToolbar(store, session)
  expect(screen.getByTestId("chip-goal")).toHaveAccessibleName(GOAL_LABEL)
})

test("Replace opens the goal for editing, Cancel leaves it, and Replace goal sends the new condition", async () => {
  const { store, session } = setup({ options: [], features: GOAL_FEATURES, goalState: { ...NO_GOAL_STATE, goal: GOAL } })
  const setGoal = jest.fn<AppState["setGoal"]>(async () => GOAL_SET)
  store.setState({ setGoal })
  await renderToolbar(store, session)
  await fireEvent.press(screen.getByTestId("chip-goal"))
  await fireEvent.press(screen.getByRole("button", { name: REPLACE_GOAL_LABEL }))
  expect(screen.getByLabelText(GOAL_CONDITION_LABEL)).toHaveDisplayValue(CONDITION)
  await fireEvent.press(screen.getByRole("button", { name: CANCEL_LABEL }))
  expect(screen.queryByLabelText(GOAL_CONDITION_LABEL)).toBeNull()
  expect(setGoal).not.toHaveBeenCalled()

  await fireEvent.press(screen.getByRole("button", { name: REPLACE_GOAL_LABEL }))
  await fireEvent.changeText(screen.getByLabelText(GOAL_CONDITION_LABEL), NEW_CONDITION)
  await fireEvent.press(screen.getByRole("button", { name: REPLACE_GOAL_SUBMIT }))
  expect(setGoal).toHaveBeenCalledWith(SESSION, NEW_CONDITION)
})

test("a finished goal shows its verdict, starts a new goal from an empty field, or is dismissed", async () => {
  const { store, session } = setup({ options: [], features: GOAL_FEATURES, goalState: { ...NO_GOAL_STATE, goal: MET } })
  const setGoal = jest.fn<AppState["setGoal"]>(async () => GOAL_SET)
  const clearGoal = jest.fn<AppState["clearGoal"]>(async () => GOAL_CLEARED)
  store.setState({ setGoal, clearGoal })
  await renderToolbar(store, session)
  expect(screen.getByTestId("chip-goal")).toHaveAccessibleName(GOAL_LABEL)
  await fireEvent.press(screen.getByTestId("chip-goal"))
  expect(screen.getByTestId("goal-status")).toHaveTextContent(VERDICTS.met)
  await fireEvent.press(screen.getByRole("button", { name: NEW_GOAL_LABEL }))
  expect(screen.getByLabelText(GOAL_CONDITION_LABEL)).toHaveDisplayValue("")
  await fireEvent.changeText(screen.getByLabelText(GOAL_CONDITION_LABEL), NEW_CONDITION)
  await fireEvent.press(screen.getByRole("button", { name: SET_GOAL_LABEL }))
  expect(setGoal).toHaveBeenCalledWith(SESSION, NEW_CONDITION)

  await fireEvent.press(screen.getByRole("button", { name: CANCEL_LABEL }))
  await fireEvent.press(screen.getByRole("button", { name: DISMISS_GOAL_LABEL }))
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

test("mode and model lead the settings strip while usage stays outside the scroll", async () => {
  const { store, session } = setup()
  store.setState({ sessions: { [SESSION]: { ...session, usage: { used: 50_000, size: 200_000 } } } })
  await renderToolbar(store, session)
  const strip = within(screen.getByTestId("composer-settings"))
  const [mode, model] = strip.getAllByRole("button")
  expect(mode).toHaveTextContent("Build")
  expect(model).toHaveTextContent("Fast model")
  expect(strip.queryByTestId("usage-chip")).toBeNull()
  await fireEvent.press(screen.getByRole("button", { name: usageLabel(25, null) }))
  expect(router.push).toHaveBeenCalledWith({ pathname: "/usage", params: { session: SESSION } })
})
