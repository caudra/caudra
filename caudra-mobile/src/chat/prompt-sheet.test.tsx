import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"

import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { restoreText, REVERT_AT_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE } from "@/acp/controls"
import { reduce } from "@/chat/reducer"
import { EDIT_PROMPT, PROMPT_ACTION_LABELS, REVERT_LABEL } from "@/chat/row-actions"
import { RESTORE_MODES } from "@/controls/model"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { PromptSheet } from "~/chat/prompt-sheet"
import { nativeNotifier } from "~/servers/notifier"
import { openStore, promptItem, SESSION, sessionWith } from "~/test/chat-session"

const FIRST_ID = "msg_01h455vb4pex5vsknk084sn02q"
const LAST_ID = "msg_01h455vb4pex5vsknk084sn02r"
const FIRST = promptItem(FIRST_ID, "Find the failing test")
const LAST = promptItem(LAST_ID, "Fix it")
const ALL_FEATURES = [REWIND_FEATURE, RETRY_FEATURE, FORK_FEATURE, REVERT_FEATURE, REVERT_AT_FEATURE, UNREVERT_FEATURE]
const UNDONE = "Revert undone."
const PREFIX = "Read this log:\n"
const SENT = `${PREFIX}line one\n  line two`

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
afterEach(() => { jest.restoreAllMocks() })

async function renderSheet(store: AppStore, promptKey: string, onClose = jest.fn()) {
  await render(
    <StoreContext value={store}>
      <PromptSheet sessionId={SESSION} promptKey={promptKey} onClose={onClose} />
    </StoreContext>
  )
  return onClose
}

function shownActions(): string[] {
  return screen.queryAllByTestId(/^prompt-(edit|retry|forkBefore|revert|undo)$/).map((button) => button.props.testID as string)
}

test.each([
  ["the last prompt", LAST.key, ["prompt-edit", "prompt-retry", "prompt-forkBefore", "prompt-revert"]],
  ["an earlier prompt", FIRST.key, ["prompt-edit", "prompt-forkBefore", "prompt-revert"]],
])("%s offers what the session lists, and Retry only on the last", async (_, key, expected) => {
  await renderSheet(openStore(sessionWith([FIRST, LAST]), ALL_FEATURES), key)
  expect(shownActions()).toEqual(expected)
})

test("a prompt without session controls still copies pasted ranges as sent", async () => {
  const session = reduce(sessionWith(), [{ type: "update", update: {
    sessionUpdate: "user_message_chunk", messageId: LAST_ID,
    content: { type: "text", text: SENT, _meta: { caudra: { pasteRanges: [{ start: PREFIX.length, end: SENT.length }] } } },
  } }])
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  const close = await renderSheet(openStore(session, []), LAST.key)
  expect(shownActions()).toEqual([])
  await fireEvent.press(screen.getByRole("button", { name: "Copy" }))
  expect(setStringAsync).toHaveBeenCalledWith(SENT)
  expect(notice).toHaveBeenCalledWith("Copied")
  expect(close).toHaveBeenCalled()
})

test("a running session offers only the fork", async () => {
  await renderSheet(openStore(sessionWith([FIRST, LAST], { turn: { promptId: null } }), ALL_FEATURES), LAST.key)
  expect(shownActions()).toEqual(["prompt-forkBefore"])
})

test("Edit asks first, then rewinds to before the prompt", async () => {
  const store = openStore(sessionWith([FIRST, LAST]), ALL_FEATURES)
  const rewindPrompt = jest.fn<AppState["rewindPrompt"]>(async () => {})
  store.setState({ rewindPrompt })
  const onClose = await renderSheet(store, FIRST.key)
  await fireEvent.press(screen.getByRole("button", { name: PROMPT_ACTION_LABELS.edit }))
  expect(rewindPrompt).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: EDIT_PROMPT }))
  expect(rewindPrompt).toHaveBeenCalledWith(SESSION, FIRST_ID)
  expect(onClose).toHaveBeenCalled()
})

test.each([
  [PROMPT_ACTION_LABELS.retry, "retryPrompt", [SESSION]],
  [PROMPT_ACTION_LABELS.forkBefore, "forkSession", [SESSION, { messageId: LAST_ID, role: "user" }]],
] as const)("%s runs at once and closes the sheet", async (label, method, args) => {
  const store = openStore(sessionWith([FIRST, LAST]), ALL_FEATURES)
  const action = jest.fn(async (..._: unknown[]) => {})
  store.setState({ [method]: action })
  const onClose = await renderSheet(store, LAST.key)
  await fireEvent.press(screen.getByRole("button", { name: label }))
  expect(action.mock.calls).toEqual([args])
  expect(onClose).toHaveBeenCalled()
})

test("Revert sends the picked mode, and a preview keeps the sheet open with the owner's answer", async () => {
  const store = openStore(sessionWith([FIRST, LAST]), ALL_FEATURES)
  const revert = jest.fn<AppState["revert"]>(async () => "preview")
  store.setState({ revert })
  const onClose = await renderSheet(store, FIRST.key)
  await fireEvent.press(screen.getByRole("button", { name: PROMPT_ACTION_LABELS.revert }))
  await fireEvent.press(screen.getByRole("radio", { name: RESTORE_MODES.files }))
  await fireEvent.press(screen.getByRole("button", { name: REVERT_LABEL }))
  expect(revert).toHaveBeenCalledWith(SESSION, { messageId: FIRST_ID, role: "user" }, "files")
  expect(screen.getByText(restoreText("preview"))).toBeOnTheScreen()
  expect(onClose).not.toHaveBeenCalled()
})

test("an applied revert closes the sheet and offers Undo", async () => {
  const store = openStore(sessionWith([FIRST, LAST]), ALL_FEATURES)
  const unrevert = jest.fn<AppState["unrevert"]>(async () => UNDONE)
  store.setState({ revert: async () => "applied", unrevert })
  const undo = jest.spyOn(nativeNotifier, "undo").mockImplementation(() => undefined)
  const onClose = await renderSheet(store, FIRST.key)
  await fireEvent.press(screen.getByRole("button", { name: PROMPT_ACTION_LABELS.revert }))
  await fireEvent.press(screen.getByRole("button", { name: REVERT_LABEL }))
  expect(undo).toHaveBeenCalledWith(restoreText("applied"), expect.any(Function))
  expect(onClose).toHaveBeenCalled()
})

test("a pending revert offers its undo", async () => {
  const store = openStore(sessionWith([FIRST, LAST]), ALL_FEATURES, { pendingRevert: true })
  const unrevert = jest.fn<AppState["unrevert"]>(async () => UNDONE)
  store.setState({ unrevert })
  await renderSheet(store, LAST.key)
  await fireEvent.press(screen.getByRole("button", { name: PROMPT_ACTION_LABELS.undo }))
  expect(unrevert).toHaveBeenCalledWith(SESSION)
  expect(screen.getByText(UNDONE)).toBeOnTheScreen()
})
