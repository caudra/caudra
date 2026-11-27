import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import { BTW_FEATURE } from "@/acp/btw"
import { FORK_FEATURE } from "@/acp/composer"
import { BTW_CATCHUP_FEATURE, BTW_SUMMARIZE_FEATURE, REVERT_AT_FEATURE, REVERT_FEATURE } from "@/acp/controls"
import { SUMMARIZE_COMMAND } from "@/btw/commands"
import { CATCHUP_QUESTION } from "@/btw/reducer"
import { ASK, NEW_THREAD } from "@/btw/words"
import { CITE_LABEL, CITE_REPLY } from "@/chat/cite-words"
import { emptySession } from "@/chat/reducer"
import { StoreContext, type AppState } from "@/store"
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

test("the sheet has nowhere to use a summary, so /summarize asks as typed", async () => {
  const { store, btwAsk } = await chat([...FEATURES, BTW_SUMMARIZE_FEATURE])
  await act(() => store.getState().setBtwOpen(SESSION))
  await fireEvent.changeText(screen.getByTestId("btw-input"), SUMMARIZE)
  await fireEvent.press(screen.getByRole("button", { name: ASK }))
  expect(btwAsk).toHaveBeenCalledWith(SESSION, SUMMARIZE, false, undefined, undefined, undefined)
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
