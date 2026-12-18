import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"

import { BTW_FEATURE } from "@/acp/btw"
import { BTW_CLARIFY_FEATURE, questionReply } from "@/acp/controls"
import { APPROVAL_NEEDED, ASK_ABOUT, OTHER, QUESTION, SUBMIT } from "@/chat/ask-words"
import { clarification, suggestable } from "@/chat/clarify"
import { askDraftKey, type QuestionAsk } from "@/chat/question"
import { emptySession } from "@/chat/reducer"
import type { Ask } from "@/chat/types"
import type { PermissionAsk } from "@/headless/asks"
import { StoreContext, type AppState } from "@/store"
import { quietStore } from "~/test/quiet-store"
import { AttentionSeat } from "./attention"

jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
jest.mock("expo-router", () => ({ ...jest.requireActual<object>("expo-router"), useIsFocused: () => true }))

const SESSION = "session"
const SEAT = "attention-seat"
const PROJECT = "Project"
const TYPED_PROJECT = "caudra"
const OWN_COLOR = "Green"
const COLORS = { header: "Colors", question: "Which colors?", options: [{ label: "Blue", description: "" }, { label: "Red", description: "" }], multiple: true, optional: false, default: [] }
const question: QuestionAsk = { kind: "question", requestId: 1, nativeId: "q", message: "", source: null, subagentId: null, questions: [COLORS] }
const form: Ask = { kind: "form", requestId: 2, message: "Name the project", schema: { type: "object", properties: { project: { type: "string", title: PROJECT } } } }
const permission: PermissionAsk = {
  kind: "permission",
  requestId: 3,
  toolCall: { toolCallId: "call", title: "Run shell", rawInput: { command: "pwd" }, _meta: { caudra: { permissionTool: "shell", permissionTargets: [{ access: "execute", kind: "command", target: "pwd" }] } } },
  options: [{ kind: "reject_once", optionId: "deny", name: "Deny" }],
}

async function seat(asks: Ask[], serverFeatures = [BTW_FEATURE, BTW_CLARIFY_FEATURE]) {
  const store = quietStore()
  const answer = jest.fn<AppState["answer"]>()
  const session = { ...emptySession(SESSION, null), readiness: "ready" as const, asks }
  store.setState({ serverFeatures, sessions: { [SESSION]: session }, connection: "online", chatConnection: "open", answer })
  await render(<StoreContext value={store}><AttentionSeat sessionId={SESSION} asks={asks} writable>{null}</AttentionSeat></StoreContext>)
  return { store, answer }
}

async function askAbout() {
  await fireEvent.press(screen.getByRole("button", { name: ASK_ABOUT }))
}

test("ask about this hides the question, keeps its picks and own words through the side question, and sends only on answer", async () => {
  const { store, answer } = await seat([question])
  await fireEvent.press(screen.getByRole("checkbox", { name: "Blue" }))
  await fireEvent.press(screen.getByRole("checkbox", { name: "Red" }))
  await fireEvent.changeText(screen.getByLabelText(OTHER), OWN_COLOR)
  await askAbout()
  expect(store.getState().btwOpen).toBe(SESSION)
  expect(store.getState().btwAbout).toEqual({ requestId: question.requestId, context: clarification(question), questions: suggestable(question) })
  expect(screen.queryByTestId(SEAT)).toBeNull()
  await act(() => store.getState().setBtwOpen(null))
  for (const color of ["Blue", "Red"]) expect(screen.getByRole("checkbox", { name: color })).toBeChecked()
  expect(screen.getByLabelText(OTHER).props.value).toBe(OWN_COLOR)
  expect(answer).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: SUBMIT }))
  expect(answer).toHaveBeenCalledWith(question.requestId, questionReply([["Blue", "Red", OWN_COLOR]]))
})

test("an answer the side question fills in waits on the form unsent", async () => {
  const { store, answer } = await seat([question])
  await askAbout()
  await act(() => {
    store.getState().editAsk(SESSION, askDraftKey(question), { answers: [{ picked: ["Red"], typed: "" }] })
    store.getState().setBtwOpen(null)
  })
  expect(screen.getByRole("checkbox", { name: "Red" })).toBeChecked()
  expect(answer).not.toHaveBeenCalled()
})

test("a server form keeps what was typed through the side question", async () => {
  const { store, answer } = await seat([form])
  await fireEvent.changeText(screen.getByLabelText(PROJECT), TYPED_PROJECT)
  await askAbout()
  expect(store.getState().btwAbout).toMatchObject({ requestId: form.requestId, context: clarification(form) })
  await act(() => store.getState().setBtwOpen(null))
  expect(screen.getByLabelText(PROJECT).props.value).toBe(TYPED_PROJECT)
  expect(answer).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: SUBMIT }))
  expect(answer).toHaveBeenCalledWith(form.requestId, { action: "accept", content: { project: TYPED_PROJECT } })
})

test("a later form cannot inherit a closed form's draft if its request ID repeats", async () => {
  const { store } = await seat([form])
  await fireEvent.changeText(screen.getByLabelText(PROJECT), TYPED_PROJECT)
  for (const asks of [[], [form]]) {
    await screen.rerender(<StoreContext value={store}><AttentionSeat sessionId={SESSION} asks={asks} writable>{null}</AttentionSeat></StoreContext>)
  }
  expect(screen.getByLabelText(PROJECT).props.value).toBe("")
})

test.each([
  ["a session without side questions about forms", [question], [BTW_FEATURE]],
  ["a permission request", [permission], [BTW_FEATURE, BTW_CLARIFY_FEATURE]],
  ["a secret", [{ ...question, questions: [{ ...COLORS, answer: { kind: "secret" as const, name: "TOKEN" } }] }], [BTW_FEATURE, BTW_CLARIFY_FEATURE]],
])("%s offers no ask about this", async (_name, asks, features) => {
  await seat(asks, features)
  expect(screen.queryByRole("button", { name: ASK_ABOUT })).toBeNull()
})

test("a permission request shows over the side question while the question waits behind it", async () => {
  const { store } = await seat([question, permission])
  await askAbout()
  const header = within(screen.getByTestId("sheet-header"))
  expect(header.getByText(APPROVAL_NEEDED)).toBeOnTheScreen()
  expect(header.queryByTestId("ask-position")).toBeNull()
  await act(() => store.getState().setBtwOpen(null))
  expect(within(screen.getByTestId("sheet-header")).getByText(QUESTION)).toBeOnTheScreen()
})
