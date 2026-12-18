import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import { BTW_FEATURE } from "@/acp/btw"
import { FORK_FEATURE } from "@/acp/composer"
import { BTW_CATCHUP_FEATURE, BTW_SUGGEST_FEATURE, BTW_SUMMARIZE_FEATURE, BTW_TASKS_FEATURE, REVERT_AT_FEATURE, REVERT_FEATURE } from "@/acp/controls"
import { SUMMARIZE_COMMAND } from "@/btw/commands"
import { CATCHUP_QUESTION } from "@/btw/reducer"
import { ASK, NEW_THREAD, NO_SUGGESTION, NOTHING_TO_SUMMARIZE, RESULT_ACTIONS, SUMMARY_ACTIONS } from "@/btw/words"
import { CITE_LABEL, CITE_REPLY } from "@/chat/cite-words"
import { emptySession } from "@/chat/reducer"
import type { Ask } from "@/chat/types"
import { StoreContext, type AppState } from "@/store"
import { ABOUT_PLAN } from "@/store/btw"
import { BtwSheet } from "~/chat/btw-sheet"
import { Composer } from "~/composer/composer"
import { nativeNotifier } from "~/servers/notifier"
import { quietStore } from "~/test/quiet-store"
import { ChatActions } from "~/workbench/chat-actions"

const SESSION = "s1"
const ASIDE = "aside-1"
const QUESTION = "Which file changed?"
const ANSWER = "The settings file changed."
const FEATURES = [BTW_FEATURE, BTW_CATCHUP_FEATURE]
const SUMMARIZE = `/${SUMMARIZE_COMMAND.name}`
const notice = { sessionId: SESSION, asideId: ASIDE }
const SESSION_ACTIONS = /^row-(edit|retry|forkBefore|fork|revert|undo)$/
const TASK = "task-1"
const LABELS = ["eu", "us"]
const WAITING: Ask = {
  kind: "question", requestId: 7, nativeId: "region", message: "", source: null, subagentId: TASK,
  questions: [{ question: "Which region?", header: "Region", multiple: false, optional: false, default: [], options: LABELS.map(label => ({ label, description: "" })) }],
}
const ABOUT = { requestId: WAITING.requestId, context: "Which region?", taskId: TASK, questions: [{ labels: LABELS, multiple: false, typed: false }] }
const SUGGESTION = { answers: [{ question: 1, pick: ["eu"] }] }

jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))
jest.mock("expo-router", () => ({ ...jest.requireActual<object>("expo-router"), useIsFocused: () => true }))

async function chat(serverFeatures = FEATURES) {
  const store = quietStore()
  const session = { ...emptySession(SESSION, null), readiness: "ready" as const, turn: { promptId: null } }
  const stop = jest.fn<AppState["stop"]>()
  const submitDraft = jest.fn<AppState["submitDraft"]>()
  const btwAsk = jest.fn<AppState["btwAsk"]>().mockResolvedValue({ asideId: ASIDE })
  store.setState({ serverFeatures, sessions: { [SESSION]: session }, chatConnection: "open", submitDraft, stop, btwAsk })
  await render(<StoreContext value={store}>
    <ChatActions sessionId={SESSION} onClose={() => undefined} />
    <Composer session={session} ready />
    <BtwSheet sessionId={SESSION} ready />
  </StoreContext>)
  return { store, stop, submitDraft, btwAsk }
}

test.each([
  { features: [], btw: false, catchUp: false },
  { features: [BTW_FEATURE], btw: true, catchUp: false },
  { features: [BTW_CATCHUP_FEATURE], btw: false, catchUp: true },
])("slash suggestions and the session controls follow $features", async ({ features, btw, catchUp }) => {
  await chat(features)
  await fireEvent.changeText(screen.getByTestId("prompt"), "/")
  expect(!!screen.queryByRole("button", { name: "/btw" })).toBe(btw)
  expect(!!screen.queryByRole("button", { name: "/catchup" })).toBe(catchUp)
  expect(!!screen.queryByRole("button", { name: CATCHUP_QUESTION })).toBe(catchUp)
})

test("choosing /btw opens the sheet and asking there leaves the main turn alone", async () => {
  const { store, btwAsk, submitDraft, stop } = await chat()
  await fireEvent.changeText(screen.getByTestId("prompt"), "/bt")
  await fireEvent.press(screen.getByRole("button", { name: "/btw" }))
  expect(btwAsk).not.toHaveBeenCalled()
  await fireEvent.changeText(screen.getByTestId("btw-input"), QUESTION)
  await fireEvent.press(screen.getByRole("button", { name: ASK }))
  expect(btwAsk).toHaveBeenCalledWith(SESSION, QUESTION, false, undefined, undefined, undefined)
  expect(screen.getByRole("button", { name: NEW_THREAD })).toBeDisabled()
  await act(() => store.getState().receiveBtw(SESSION, { type: "update", update: {
    ...notice, type: "session", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: ANSWER } }
  } }))
  expect(screen.getByTestId("agent-message")).toHaveTextContent(ANSWER)
  expect(submitDraft).not.toHaveBeenCalled()
  expect(stop).not.toHaveBeenCalled()
})

test("the side thread reads as a chat that stops on Stop, and its rows cite into the conversation but never fork or revert it", async () => {
  const { store } = await chat([...FEATURES, FORK_FEATURE, REVERT_FEATURE, REVERT_AT_FEATURE])
  const stopBtw = jest.fn<AppState["stopBtw"]>().mockResolvedValue(true)
  const addContext = jest.fn<AppState["addContext"]>(() => true)
  store.setState({ stopBtw, addContext })
  jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  await fireEvent.changeText(screen.getByTestId("prompt"), `/btw ${QUESTION}`)
  await fireEvent.press(screen.getByTestId("send"))
  expect(screen.getByTestId("btw-exchange")).toHaveTextContent(QUESTION)
  await act(() => store.getState().receiveBtw(SESSION, { type: "update", update: {
    ...notice, type: "session", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: ANSWER } }
  } }))
  await fireEvent.press(screen.getByTestId("btw-stop"))
  expect(stopBtw).toHaveBeenCalledWith(SESSION)
  await fireEvent(screen.getByTestId("agent-message"), "longPress")
  expect(screen.queryAllByTestId(SESSION_ACTIONS)).toEqual([])
  await fireEvent.press(screen.getByRole("button", { name: CITE_LABEL }))
  expect(addContext).toHaveBeenCalledWith(SESSION, { label: CITE_REPLY, text: ANSWER, source: { kind: "selection" } })
})

test("sending a typed /btw while running asks beside the conversation", async () => {
  const { btwAsk, submitDraft, stop } = await chat()
  await fireEvent.changeText(screen.getByTestId("prompt"), `/btw ${QUESTION}`)
  expect(screen.queryByTestId("guide")).toBeNull()
  await fireEvent.press(screen.getByTestId("send"))
  expect(screen.getByTestId("btw-sheet")).toBeOnTheScreen()
  expect(btwAsk).toHaveBeenCalledWith(SESSION, QUESTION, false, undefined, undefined, undefined)
  expect(submitDraft).not.toHaveBeenCalled()
  expect(stop).not.toHaveBeenCalled()
})

test("choosing /catchup asks for a summary without sending a main prompt", async () => {
  const { btwAsk, submitDraft } = await chat([BTW_CATCHUP_FEATURE])
  await fireEvent.changeText(screen.getByTestId("prompt"), "/ca")
  await fireEvent.press(screen.getByRole("button", { name: "/catchup" }))
  expect(screen.getByTestId("btw-sheet")).toHaveTextContent(CATCHUP_QUESTION, { exact: false })
  expect(btwAsk).toHaveBeenCalledWith(SESSION, "", false, undefined, undefined, { catchUp: {} })
  expect(submitDraft).not.toHaveBeenCalled()
})

test("the side palette completes /summarize and keeps it when there is nothing to summarize", async () => {
  const { store, btwAsk } = await chat([...FEATURES, BTW_SUMMARIZE_FEATURE])
  const error = jest.spyOn(nativeNotifier, "error").mockImplementation(() => {})
  await act(() => store.getState().setBtwOpen(SESSION))
  await fireEvent.changeText(screen.getByTestId("btw-input"), "/su")
  await fireEvent.press(screen.getByRole("button", { name: SUMMARIZE }))
  await fireEvent.press(screen.getByRole("button", { name: ASK }))
  expect(screen.getByTestId("btw-input")).toHaveDisplayValue(`${SUMMARIZE} `)
  expect(error).toHaveBeenCalledWith(NOTHING_TO_SUMMARIZE)
  expect(btwAsk).not.toHaveBeenCalled()
  error.mockRestore()
})

test("closing while answering keeps the follow-up draft and the current task's history", async () => {
  const { store, btwAsk } = await chat([...FEATURES, BTW_TASKS_FEATURE])
  const followUp = "Why?"
  await act(async () => {
    store.getState().setBtwOpen(SESSION)
    await store.getState().askBtw(SESSION, QUESTION, TASK)
  })
  await fireEvent.changeText(screen.getByTestId("btw-input"), followUp)
  expect(screen.getByTestId("btw-busy")).toBeOnTheScreen()
  expect(screen.queryByRole("button", { name: NEW_THREAD })).toBeNull()
  await fireEvent.press(screen.getByRole("button", { name: "Close" }))
  await act(() => {
    store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, taskId: TASK, outcome: "answered", answer: ANSWER } })
    store.getState().setBtwOpen(SESSION)
  })
  expect(screen.getByTestId("btw-input")).toHaveDisplayValue(followUp)
  expect(screen.getByTestId("agent-message")).toHaveTextContent(ANSWER)
  btwAsk.mockResolvedValueOnce({ asideId: "follow-up" })
  await fireEvent.press(screen.getByRole("button", { name: ASK }))
  expect(btwAsk).toHaveBeenLastCalledWith(SESSION, followUp, false, TASK, undefined, undefined)
  expect(screen.getAllByTestId("btw-exchange")).toHaveLength(2)
})

test.each(["chat", "plan"] as const)("using a %s summary appends to the main draft without sending either draft", async origin => {
  const { store, btwAsk, submitDraft } = await chat([...FEATURES, BTW_SUMMARIZE_FEATURE])
  const main = "Keep this draft"
  await fireEvent.changeText(screen.getByTestId("prompt"), main)
  await act(() => {
    if (origin === "plan") store.setState({
      sessions: { [SESSION]: { ...store.getState().sessions[SESSION], turn: null } },
      statuses: { [SESSION]: { session: SESSION, state: { blocked: "plan" }, holder: "server", subagents: [], more: 0 } },
    })
    store.getState().setBtwOpen(SESSION, origin === "plan" ? ABOUT_PLAN : undefined)
    store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, asideId: "earlier", outcome: "answered", answer: ANSWER } })
  })
  await fireEvent.changeText(screen.getByTestId("btw-input"), QUESTION)
  await fireEvent.press(screen.getByRole("button", { name: SUMMARY_ACTIONS[origin] }))
  expect(btwAsk).toHaveBeenCalledWith(SESSION, "", false, undefined, undefined, { summarize: { target: origin } })
  await act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, outcome: "answered", answer: ANSWER } }))
  await fireEvent.press(screen.getByRole("button", { name: RESULT_ACTIONS[origin] }))
  expect(screen.queryByTestId("btw-sheet")).toBeNull()
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(`${main}\n\n${ANSWER}`)
  expect(submitDraft).not.toHaveBeenCalled()
  await act(() => store.getState().setBtwOpen(SESSION, origin === "plan" ? ABOUT_PLAN : undefined))
  expect(screen.getByTestId("btw-input")).toHaveDisplayValue(QUESTION)
  expect(screen.queryByTestId("btw-use")).toBeNull()
})

async function form() {
  const { store, btwAsk } = await chat([...FEATURES, BTW_TASKS_FEATURE, BTW_SUGGEST_FEATURE, BTW_SUMMARIZE_FEATURE])
  await act(() => {
    store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION], asks: [WAITING] } } })
    store.getState().setBtwOpen(SESSION, ABOUT)
  })
  return { store, btwAsk }
}

test("clarifications use the form's task and literal text, and applying suggestions leaves the form open", async () => {
  const { store, btwAsk } = await form()
  await fireEvent.changeText(screen.getByTestId("btw-input"), "/catchup")
  expect(screen.queryByRole("button", { name: "/catchup" })).toBeNull()
  await fireEvent.press(screen.getByRole("button", { name: ASK }))
  expect(btwAsk).toHaveBeenCalledWith(SESSION, "/catchup", false, TASK, ABOUT.context, undefined)
  await act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, outcome: "answered", answer: ANSWER } }))
  btwAsk.mockResolvedValueOnce({ asideId: "suggestion" })
  await fireEvent.press(screen.getByRole("button", { name: SUMMARY_ACTIONS.question }))
  expect(btwAsk).toHaveBeenLastCalledWith(SESSION, "", false, TASK, ABOUT.context, { suggest: ABOUT.questions })
  await act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, asideId: "suggestion", outcome: "answered", suggestion: SUGGESTION } }))
  await fireEvent.press(screen.getByRole("button", { name: RESULT_ACTIONS.question }))
  expect(store.getState().askDrafts[SESSION]?.[String(WAITING.requestId)]?.answers).toEqual([{ picked: ["eu"], typed: "" }])
  expect(store.getState().sessions[SESSION].asks).toEqual([WAITING])
  expect(screen.queryByTestId("btw-sheet")).toBeNull()
})

test("a mismatched suggestion explains why it cannot fill the waiting form", async () => {
  const { store } = await form()
  await fireEvent.changeText(screen.getByTestId("btw-input"), SUMMARIZE)
  await fireEvent.press(screen.getByRole("button", { name: ASK }))
  await act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, outcome: "answered", answer: ANSWER } }))
  expect(screen.getByTestId("btw-unmatched")).toHaveTextContent(NO_SUGGESTION)
  expect(screen.queryByTestId("btw-use")).toBeNull()
})

test("switching to a new form never carries over the previous request's suggestion or draft", async () => {
  const { store } = await form()
  await fireEvent.changeText(screen.getByTestId("btw-input"), QUESTION)
  await fireEvent.press(screen.getByTestId("btw-summarize"))
  await act(() => {
    const next = { ...WAITING, requestId: 8 }
    store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION], asks: [next] } } })
    store.getState().setBtwOpen(SESSION, { ...ABOUT, requestId: next.requestId })
    store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, outcome: "answered", suggestion: SUGGESTION } })
  })
  expect(screen.getByTestId("btw-input")).toHaveDisplayValue("")
  expect(screen.queryByTestId("btw-use")).toBeNull()
})

test("New thread starts the next catch-up fresh, and Forget clears and closes the thread", async () => {
  const { store, btwAsk, submitDraft } = await chat()
  await fireEvent.press(screen.getByRole("button", { name: CATCHUP_QUESTION }))
  expect(btwAsk).toHaveBeenLastCalledWith(SESSION, "", false, undefined, undefined, { catchUp: {} })
  const finish = () => act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...notice, outcome: "answered", answer: ANSWER } }))
  await finish()
  await fireEvent.press(screen.getByRole("button", { name: NEW_THREAD }))
  expect(screen.queryByText(ANSWER)).toBeNull()
  await fireEvent.changeText(screen.getByTestId("btw-input"), "/catchup tests")
  await fireEvent.press(screen.getByRole("button", { name: ASK }))
  expect(btwAsk).toHaveBeenLastCalledWith(SESSION, "", true, undefined, undefined, { catchUp: { focus: "tests" } })
  await finish()
  await fireEvent.press(screen.getByRole("button", { name: "Forget" }))
  expect(screen.queryByTestId("btw-sheet")).toBeNull()
  expect(store.getState().btwThreads[SESSION]).toEqual({ exchanges: [], fresh: true })
  expect(submitDraft).not.toHaveBeenCalled()
})
