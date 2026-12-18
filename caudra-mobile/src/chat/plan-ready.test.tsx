import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { Alert, type AlertButton } from "react-native"

import { IMPLEMENT_PLAN_FEATURE, PLAN_READY_TEXTS } from "@/acp/controls"
import { BTW_FEATURE } from "@/acp/btw"
import { btwOrigin } from "@/store/btw"
import { CANCEL_LABEL } from "@/controls/model"
import type { PaneState } from "@/events/stream"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { PlanReady } from "~/chat/plan-ready"
import { nativeNotifier } from "~/servers/notifier"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

const PLAN_WAITS: PaneState = { blocked: "plan" }
const WARNING = "The plan's images stayed behind."
const REFUSED = "The session is gone."
const CHOICES = ["plan-implement", "plan-clear-implement", "plan-refine"]

afterEach(() => {
  jest.restoreAllMocks()
})

function told(store: AppStore, state: PaneState) {
  store.setState({ statuses: { [SESSION]: { session: SESSION, state, holder: "server", subagents: [], more: 0 } } })
}

/** The card of a session that offers `features`, while `state` is what the session tells. */
async function shown(features: string[], state: PaneState = PLAN_WAITS, implementPlan: AppState["implementPlan"] = async () => null, ready = true) {
  const store = openStore(sessionWith(), features)
  const implement = jest.fn(implementPlan)
  const onRefine = jest.fn()
  store.setState({ implementPlan: implement })
  told(store, state)
  await render(
    <StoreContext value={store}>
      <PlanReady sessionId={SESSION} ready={ready} onRefine={onRefine} />
    </StoreContext>
  )
  return { store, implement, onRefine }
}

/** Answers the next native alert with its button `text`. */
function answerAlert(text: string) {
  return jest.spyOn(Alert, "alert").mockImplementation((_title, _message, buttons?: AlertButton[]) => buttons?.find((button) => button.text === text)?.onPress?.())
}

test("asking about the plan keeps it open without starting implementation", async () => {
  const { store, implement } = await shown([IMPLEMENT_PLAN_FEATURE, BTW_FEATURE])
  await fireEvent.press(screen.getByText(PLAN_READY_TEXTS.title))
  expect(screen.queryByTestId("plan-implement")).toBeNull()
  await fireEvent.press(screen.getByTestId("plan-ask"))
  expect(store.getState().btwOpen).toBe(SESSION)
  expect(btwOrigin(store.getState(), SESSION)).toBe("plan")
  expect(implement).not.toHaveBeenCalled()
  expect(screen.getByTestId("plan-ready")).toBeOnTheScreen()
})

test("a finished plan offers the three choices, each with its hint", async () => {
  await shown([IMPLEMENT_PLAN_FEATURE])
  expect(screen.queryByTestId("plan-ask")).toBeNull()

  const card = screen.getByTestId("plan-ready")
  expect(card).toHaveTextContent(PLAN_READY_TEXTS.title, { exact: false })
  expect(screen.getByTestId("plan-implement")).toHaveTextContent(PLAN_READY_TEXTS.implement + PLAN_READY_TEXTS.implementHint)
  expect(screen.getByTestId("plan-clear-implement")).toHaveTextContent(PLAN_READY_TEXTS.clear + PLAN_READY_TEXTS.clearHint)
  expect(screen.getByTestId("plan-refine")).toHaveTextContent(PLAN_READY_TEXTS.refine + PLAN_READY_TEXTS.refineHint)
})

test.each([
  ["an owner that cannot implement the plan", [], PLAN_WAITS],
  ["a session that is working", [IMPLEMENT_PLAN_FEATURE], "working" as const],
  ["a session that waits on a question", [IMPLEMENT_PLAN_FEATURE], { blocked: "question" } as const],
])("%s offers no card", async (_, features, state) => {
  await shown(features, state)

  expect(screen.queryByTestId("plan-ready")).toBeNull()
})

test("a session not ready here shows the choices but takes none", async () => {
  const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {})
  const { implement, onRefine } = await shown([IMPLEMENT_PLAN_FEATURE], PLAN_WAITS, undefined, false)

  for (const testID of CHOICES) {
    expect(screen.getByTestId(testID)).toBeDisabled()
    await fireEvent.press(screen.getByTestId(testID))
  }

  expect(implement).not.toHaveBeenCalled()
  expect(onRefine).not.toHaveBeenCalled()
  expect(alert).not.toHaveBeenCalled()
})

test("Implement plan implements it in the same context, holds the choices meanwhile, and tells a warning", async () => {
  let finish: (warning: string | null) => void = () => undefined
  const message = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  const { implement } = await shown([IMPLEMENT_PLAN_FEATURE], PLAN_WAITS, () => new Promise((resolve) => (finish = resolve)))

  await fireEvent.press(screen.getByTestId("plan-implement"))

  expect(implement.mock.calls).toEqual([[SESSION, false]])
  expect(screen.getByTestId("plan-implement")).toBeDisabled()
  expect(screen.getByTestId("plan-clear-implement")).toBeDisabled()
  expect(screen.getByTestId("plan-refine")).toBeDisabled()
  await act(async () => finish(WARNING))
  expect(message.mock.calls).toEqual([[WARNING]])
  expect(screen.getByTestId("plan-implement")).toBeEnabled()
})

test("Clear context and implement asks first, and only the confirmation implements the plan", async () => {
  const { implement } = await shown([IMPLEMENT_PLAN_FEATURE])
  const cancel = answerAlert(CANCEL_LABEL)

  await fireEvent.press(screen.getByTestId("plan-clear-implement"))
  expect(cancel).toHaveBeenCalledTimes(1)
  expect(implement).not.toHaveBeenCalled()

  answerAlert(PLAN_READY_TEXTS.clear)
  await fireEvent.press(screen.getByTestId("plan-clear-implement"))
  await act(async () => undefined)
  expect(implement.mock.calls).toEqual([[SESSION, true]])
})

test("a plan the session cannot implement says why", async () => {
  const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {})
  await shown([IMPLEMENT_PLAN_FEATURE], PLAN_WAITS, async () => {
    throw new Error(REFUSED)
  })

  await fireEvent.press(screen.getByTestId("plan-implement"))
  await act(async () => undefined)

  expect(alert.mock.calls).toEqual([[PLAN_READY_TEXTS.failed, REFUSED]])
  expect(screen.getByTestId("plan-implement")).toBeEnabled()
})

test("Refine plan hides the card for the message box until the plan stops waiting", async () => {
  const { store, onRefine } = await shown([IMPLEMENT_PLAN_FEATURE])

  await fireEvent.press(screen.getByTestId("plan-refine"))
  expect(onRefine).toHaveBeenCalledTimes(1)
  expect(screen.queryByTestId("plan-ready")).toBeNull()
  await act(async () => told(store, PLAN_WAITS))
  expect(screen.queryByTestId("plan-ready")).toBeNull()

  await act(async () => told(store, "working"))
  await act(async () => told(store, PLAN_WAITS))
  expect(screen.getByTestId("plan-ready")).toBeVisible()
})
