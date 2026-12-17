import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { AppState, type AppStateStatus } from "react-native"

import { ConfirmNeeded, RevisionChanged, type AppsApi, type CallOutcome, type ConfirmRequest } from "@/apps/api"
import { ACTIVE_REVISION, APP, detail, OLDER_REVISION } from "@/apps/fixture"
import { StoreContext } from "@/store"
import { AppSheet } from "~/apps/app-sheet"
import { APP_CHANGED, APPROVAL_FAILED, CALL_FAILED, INVALID_INPUT } from "~/apps/tool-runner"
import { quietStore } from "~/test/quiet-store"

const presetState = AppState.currentState
const INPUT = { title: "Daily", count: 2 }
const POST = { revision: ACTIVE_REVISION, tool: "post", input: INPUT }
const REQUEST: ConfirmRequest = {
  tool: POST.tool, input: { count: 2, title: "Daily" }, description: "Replace the report.", destructive: true, approval: "first-approval",
  connections: [{ role: "tracker", service: "github", label: "Work", connection: "account", methods: ["POST"], identity: "owner" }],
}
const RUN = "Run tool"
const ALLOW = "Allow once"
const REVIEW = "Review call"
const INPUT_LABEL = "Input (JSON)"

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

afterEach(() => {
  Object.assign(AppState, { currentState: presetState })
  jest.restoreAllMocks()
})

const press = (label: string) => fireEvent.press(screen.getByLabelText(label))

async function show() {
  AppState.currentState = "active"
  const store = quietStore()
  const call = jest.fn<AppsApi["call"]>()
  const load = jest.fn<AppsApi["detail"]>(async () => detail())
  const onClose = jest.fn<() => void>()
  store.setState({ appsApi: { ...store.getState().appsApi, call, detail: load, runs: async () => ({ items: [], next: null }) } })
  await render(<StoreContext value={store}><AppSheet name={APP} onClose={onClose} /></StoreContext>)
  return { call, load, onClose, store }
}

async function readToEnd() {
  const body = screen.getByTestId("sheet-body")
  await fireEvent(body, "layout", { nativeEvent: { layout: { height: 480 } } })
  await fireEvent(body, "contentSizeChange", 320, 400)
}

async function post() {
  await press("Open post")
  await fireEvent.changeText(screen.getByLabelText(INPUT_LABEL), JSON.stringify(INPUT))
  await press(REVIEW)
  await readToEnd()
  await press(RUN)
}

test("even a read requires valid JSON and review to the end; editing clears the selectable result", async () => {
  const { call } = await show()
  call.mockResolvedValue({ ok: true, value: { count: 0 } })
  await press("Open notes")
  for (const invalid of ["{", "1e999"]) {
    await fireEvent.changeText(screen.getByLabelText(INPUT_LABEL), invalid)
    await press(REVIEW)
    expect(screen.getByText(INVALID_INPUT)).toBeOnTheScreen()
  }
  await fireEvent.changeText(screen.getByLabelText(INPUT_LABEL), "false")
  await press(REVIEW)
  expect(screen.getByText("false")).toBeOnTheScreen()
  expect(screen.getByLabelText(RUN)).toBeDisabled()
  expect(call).not.toHaveBeenCalled()
  await readToEnd()
  await press(RUN)
  expect(call).toHaveBeenCalledWith(APP, { revision: ACTIVE_REVISION, tool: "notes", input: false }, expect.anything())
  expect(screen.getByText(/"count": 0/)).toHaveProp("selectable", true)
  await press("Edit input")
  expect(screen.queryByText(/"count": 0/)).toBeNull()
})

test("a changed grant needs a new review and one explicit approval per request", async () => {
  const { call } = await show()
  const changed = { ...REQUEST, approval: "new-approval", connections: [{ ...REQUEST.connections[0], methods: ["DELETE"] }] }
  call.mockRejectedValueOnce(new ConfirmNeeded(REQUEST)).mockRejectedValueOnce(new ConfirmNeeded(changed)).mockResolvedValue({ ok: true, value: null })
  await post()
  expect(call).toHaveBeenCalledTimes(1)
  expect(call).toHaveBeenCalledWith(APP, POST, expect.anything())
  expect(screen.getByText(REQUEST.description)).toBeOnTheScreen()
  expect(screen.getByText(/delete or overwrite/)).toBeOnTheScreen()
  expect(screen.getByText(/Work .*owner/)).toBeOnTheScreen()
  expect(screen.getByText(/account, role tracker: POST/)).toBeOnTheScreen()
  expect(screen.getByText(/"title": "Daily"/)).toBeOnTheScreen()
  expect(screen.queryByText(REQUEST.approval)).toBeNull()
  expect(screen.getByLabelText(ALLOW)).toBeDisabled()
  await readToEnd()
  await press(ALLOW)
  expect(call).toHaveBeenLastCalledWith(APP, { ...POST, approval: REQUEST.approval, confirm: "once" }, expect.anything())
  expect(screen.getByText(/tracker: DELETE/)).toBeOnTheScreen()
  expect(screen.getByLabelText(ALLOW)).toBeDisabled()
  await readToEnd()
  await press(ALLOW)
  expect(call).toHaveBeenLastCalledWith(APP, { ...POST, approval: changed.approval, confirm: "once" }, expect.anything())
  expect(screen.getByText("null")).toBeOnTheScreen()
})

test("declining never sends an approval, and a repeated challenge stops", async () => {
  const { call } = await show()
  call.mockRejectedValue(new ConfirmNeeded(REQUEST))
  await post()
  await press("Decline")
  expect(call).toHaveBeenCalledTimes(1)
  await post()
  await readToEnd()
  await press(ALLOW)
  expect(screen.getByText(APPROVAL_FAILED)).toBeOnTheScreen()
  expect(screen.queryByLabelText(ALLOW)).toBeNull()
  expect(call).toHaveBeenCalledTimes(3)
})

test("a revision refusal reloads details without retrying", async () => {
  const { call, load } = await show()
  call.mockRejectedValue(new RevisionChanged(OLDER_REVISION))
  load.mockResolvedValue(detail({ revision: OLDER_REVISION }))
  await post()
  expect(screen.getByText(APP_CHANGED)).toBeOnTheScreen()
  expect(load).toHaveBeenCalledTimes(2)
  expect(call).toHaveBeenCalledTimes(1)
  expect(screen.queryByLabelText(ALLOW)).toBeNull()
})

test.each(["background", "close", "revision"])("%s aborts a pending call and drops late results", async (reason) => {
  let notify: ((state: AppStateStatus) => void) | undefined
  jest.spyOn(AppState, "addEventListener").mockImplementation((_, handler) => {
    notify = handler
    return { remove: jest.fn() }
  })
  const { call, store, onClose } = await show()
  let finish: (value: CallOutcome) => void = () => {}
  call.mockImplementation(() => new Promise((resolve) => { finish = resolve }))
  await post()
  const signal = call.mock.calls[0][2]
  if (reason === "background") await act(async () => notify?.("background"))
  if (reason === "close") {
    await press("Close")
    expect(onClose).toHaveBeenCalled()
  }
  if (reason === "revision") await act(async () => store.setState({ appChanges: { [APP]: { app: APP, revision: OLDER_REVISION, state_clock: null } } }))
  expect(signal?.aborted).toBe(true)
  if (reason !== "revision") await press("Open notes")
  await act(async () => finish({ ok: true, value: "stale" }))
  expect(screen.queryByText(/stale/)).toBeNull()
})

test("repeat taps send one call and failures do not expose transport details", async () => {
  const { call } = await show()
  call.mockRejectedValueOnce(new Error(REQUEST.approval)).mockResolvedValue({ ok: false, error: { kind: "denied", message: "Not allowed" } })
  await press("Open notes")
  await press(REVIEW)
  await readToEnd()
  const submit = screen.getByLabelText(RUN)
  await act(async () => {
    await fireEvent.press(submit)
    await fireEvent.press(submit)
  })
  expect(call).toHaveBeenCalledTimes(1)
  expect(screen.getByText(CALL_FAILED)).toBeOnTheScreen()
  expect(screen.queryByText(REQUEST.approval)).toBeNull()
  await press("Back to app")
  await post()
  expect(screen.getByText("denied: Not allowed")).toBeOnTheScreen()
})
