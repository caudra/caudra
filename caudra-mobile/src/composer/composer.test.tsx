import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { getDocumentAsync } from "expo-document-picker"
import { launchCameraAsync, launchImageLibraryAsync, requestCameraPermissionsAsync } from "expo-image-picker"

import { PDF_FEATURE } from "@/acp/composer"
import { QUEUE_REFUSAL_TEXTS, type OwnerQueue, type QueueMutation } from "@/acp/controls"
import { WAITS_FOR_CONNECTION } from "@/chat/outbox"
import { emptySession } from "@/chat/reducer"
import type { ChatSession, Readiness } from "@/chat/types"
import { ATTACHMENTS_TOO_LARGE, MAX_ATTACHMENTS, type Attachment } from "@/composer/draft"
import { expandedText, pasteLabel } from "@/composer/pastes"
import { EDIT_GONE, EDIT_SAVE, EDIT_SEND } from "@/composer/lanes"
import { MENU_LABELS, NEXT_LABEL, SEND_DELIVERY, SEND_LABEL } from "@/composer/send-keys"
import { featureNotice } from "@/connection/compatibility"
import { lockedText } from "@/headless/composer"
import { MAY_HAVE_BEEN_SENT } from "@/headless/held-prompts"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { Composer } from "~/composer/composer"
import type { PickSource } from "~/composer/pick-attachment"
import { DISCARD_QUESTION, PASTE_TITLE } from "~/composer/paste-editor"
import { nativeNotifier } from "~/servers/notifier"
import { openStore } from "~/test/chat-session"
import { quietStore } from "~/test/quiet-store"
import { doubleTap } from "~/test/double-tap"

const SESSION = "s1"
const PROMPT = "Explain the failing test"
const RUNNING = { promptId: null }
const LOCKED: Readiness[] = ["held", "closed"]
const URI = "file:///cache/diagram.png"
const PASTED = "first line\nsecond line\nthird line"
const PASTED_LABEL = pasteLabel({ id: 1, text: PASTED })
const EDITED = "only line"
const CHIP_NAME = `${PASTE_TITLE}, 3 lines`
const OTHER_SESSION = "s2"
const QUEUED = "Check the parser"
const QUEUE: OwnerQueue = { revision: 1, delivery: "separate", items: [{ id: 9, messageId: "m9", lane: "queue", controller: null, summary: QUEUED, editing: false, attachments: { images: 0, documents: 0, commits: 0, mentions: 0 } }] }

jest.mock("expo-image-picker", () => ({ launchImageLibraryAsync: jest.fn(), requestCameraPermissionsAsync: jest.fn(), launchCameraAsync: jest.fn() }))
jest.mock("expo-document-picker", () => ({ getDocumentAsync: jest.fn() }))
jest.mock("expo-file-system", () => ({ File: class { size = 1; base64 = async () => "YQ==" } }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
afterEach(() => { jest.restoreAllMocks(); jest.clearAllMocks() })

function session(readiness: Readiness, turn: ChatSession["turn"] = null): ChatSession {
  return { ...emptySession(SESSION, null), readiness, turn }
}

function composer(shown: ChatSession, store: AppStore) {
  return (
    <StoreContext value={store}>
      <Composer session={shown} ready={shown.readiness === "ready"} />
    </StoreContext>
  )
}

async function renderComposer(shown: ChatSession, store = quietStore()) {
  return render(composer(shown, store))
}

async function pick(source: PickSource) {
  await fireEvent.press(screen.getByTestId("attach"))
  await fireEvent.press(within(screen.getByTestId("attach-menu")).getByRole("button", { name: source }))
}

async function editQueued(queue = QUEUE) {
  const shown = session("ready", RUNNING)
  const store = openStore(shown, [], { queue })
  await renderComposer(shown, store)
  await fireEvent.changeText(screen.getByTestId("prompt"), PROMPT)
  await fireEvent.press(screen.getByTestId("queue-summary"))
  await fireEvent.press(screen.getAllByTestId("queued-menu")[0])
  await fireEvent.press(screen.getByTestId("queued-edit"))
  expect(screen.getByText(QUEUED)).toBeSelected()
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(QUEUED)
  return store
}

test("Cancel returns the draft that was in the composer before Edit", async () => {
  await editQueued()
  await fireEvent.press(screen.getByTestId("queue-edit-cancel"))
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(PROMPT)
})

type QueueChannel = ReturnType<AppState["readyChannel"]>

function answerQueue(store: AppStore, changeOwnerQueue: QueueChannel["changeOwnerQueue"]) {
  const channel: Pick<QueueChannel, "changeOwnerQueue"> = { changeOwnerQueue }
  store.setState({ readyChannel: () => channel as QueueChannel })
}

test("Save edits the owner's entry once and restores even text added while it waited", async () => {
  const store = await editQueued()
  const answer = Promise.withResolvers<QueueMutation>()
  const changeOwnerQueue = jest.fn<QueueChannel["changeOwnerQueue"]>(() => answer.promise)
  answerQueue(store, changeOwnerQueue)
  await fireEvent.changeText(screen.getByTestId("prompt"), EDITED)
  const save = screen.getByRole("button", { name: EDIT_SAVE })
  await doubleTap(save)
  expect(changeOwnerQueue.mock.calls).toEqual([[SESSION, QUEUE.revision, { kind: "edit", id: QUEUE.items[0].id, prompt: [{ type: "text", text: EDITED }] }]])
  await act(async () => {
    store.getState().updateOutsideDraft(SESSION, (draft) => ({ ...draft, text: `${draft.text}\n${PASTED}` }))
    answer.resolve({ queue: QUEUE, outcome: { status: "applied" } })
  })
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(`${PROMPT}\n${PASTED}`)
})

test("a refused Save keeps the edit and the same draft can be saved again", async () => {
  const store = await editQueued()
  const change = jest.fn<QueueChannel["changeOwnerQueue"]>()
    .mockResolvedValueOnce({ queue: QUEUE, outcome: { status: "notApplied", reason: "beingEdited" } })
    .mockResolvedValueOnce({ queue: QUEUE, outcome: { status: "applied" } })
  answerQueue(store, change)
  await fireEvent.changeText(screen.getByTestId("prompt"), EDITED)
  await fireEvent.press(screen.getByRole("button", { name: EDIT_SAVE }))
  expect(screen.getByText(QUEUE_REFUSAL_TEXTS.beingEdited)).toBeOnTheScreen()
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(EDITED)
  await fireEvent.press(screen.getByRole("button", { name: EDIT_SAVE }))
  expect(change).toHaveBeenCalledTimes(2)
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(PROMPT)
})

test("other rows cannot replace an edit, and a prompt starting during Save waits for an explicit Send", async () => {
  const other = { ...QUEUE.items[0], id: 10, messageId: "m10", summary: "Next question" }
  const store = await editQueued({ ...QUEUE, items: [...QUEUE.items, other] })
  const answer = Promise.withResolvers<QueueMutation>()
  answerQueue(store, () => answer.promise)
  const submitDraft = jest.fn<AppState["submitDraft"]>(() => true)
  await act(() => store.setState({ submitDraft }))
  await fireEvent.press(screen.getByTestId("queued-menu"))
  expect(screen.queryByTestId("queued-edit")).toBeNull()
  expect(screen.getByTestId("queued-delete")).toBeOnTheScreen()
  await fireEvent.changeText(screen.getByTestId("prompt"), EDITED)
  await fireEvent.press(screen.getByRole("button", { name: EDIT_SAVE }))
  expect(screen.queryByTestId("queued-menu")).toBeNull()
  expect(screen.queryByTestId("queued-delete")).toBeNull()
  const remaining = { ...QUEUE, revision: 2, items: [other] }
  await act(() => store.getState().receiveOwnerQueue(SESSION, remaining))
  expect(screen.getByRole("button", { name: EDIT_SEND })).toBeDisabled()
  await act(async () => answer.resolve({ queue: remaining, outcome: { status: "notApplied", reason: "gone" } }))
  expect(screen.getByText(EDIT_GONE)).toBeOnTheScreen()
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(EDITED)
  expect(submitDraft).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: EDIT_SEND }))
  expect(submitDraft.mock.calls).toEqual([[SESSION, expect.objectContaining({ text: EDITED }), SEND_DELIVERY.next]])
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(PROMPT)
})

test("when the entry starts, Send submits the edit once and never the restored draft", async () => {
  const store = await editQueued()
  const submitDraft = jest.fn<AppState["submitDraft"]>(() => true)
  await act(() => {
    store.setState({ submitDraft })
    store.getState().patchControls(SESSION, { queue: { ...QUEUE, items: [] } })
  })
  expect(screen.getByText(EDIT_GONE)).toBeOnTheScreen()
  const send = screen.getByRole("button", { name: EDIT_SEND })
  await doubleTap(send)
  expect(submitDraft.mock.calls).toEqual([[SESSION, expect.objectContaining({ text: QUEUED }), SEND_DELIVERY.next]])
  expect(screen.getByTestId("prompt")).toHaveDisplayValue(PROMPT)
})

test.each(LOCKED)("a %s session says why it takes no text and offers only a disabled Send", async (readiness) => {
  await renderComposer(session(readiness, RUNNING))

  const prompt = screen.getByTestId("prompt")
  expect(prompt).toHaveProp("editable", false)
  expect(prompt).toHaveProp("placeholder", lockedText(readiness))
  expect(screen.queryByTestId("stop")).toBeNull()
  expect(screen.queryByTestId("guide")).toBeNull()
  expect(screen.getByTestId("send")).toBeDisabled()
})

test("an idle session offers Send alone", async () => {
  await renderComposer(session("ready"))

  expect(screen.getByTestId("prompt")).toHaveProp("editable", true)
  expect(screen.getByTestId("send")).toHaveAccessibleName(SEND_LABEL)
  expect(screen.queryByTestId("stop")).toBeNull()
  expect(screen.queryByTestId("guide")).toBeNull()
})

test("a running session offers Stop, Guide, and Next, and Stop stops it", async () => {
  const store = quietStore()
  const stop = jest.fn<AppState["stop"]>()
  store.setState({ stop })
  await renderComposer(session("ready", RUNNING), store)

  expect(screen.getByTestId("guide")).toHaveAccessibleName(MENU_LABELS.guide)
  expect(screen.getByTestId("send")).toHaveAccessibleName(NEXT_LABEL)
  await fireEvent.press(screen.getByTestId("stop"))
  expect(stop).toHaveBeenCalledWith(SESSION)
})

test("Send hands the typed prompt to the store", async () => {
  const store = quietStore()
  const submitDraft = jest.fn<AppState["submitDraft"]>(() => true)
  store.setState({ submitDraft })
  await renderComposer(session("ready"), store)

  expect(screen.getByTestId("send")).toBeDisabled()
  await fireEvent.changeText(screen.getByTestId("prompt"), PROMPT)
  await fireEvent.press(screen.getByTestId("send"))
  expect(submitDraft).toHaveBeenCalledWith(SESSION, expect.objectContaining({ text: PROMPT }), SEND_DELIVERY.next)
})

test("a prompt sent before the chat connects waits with Edit and Cancel, and Edit puts it back in the box", async () => {
  const store = quietStore()
  store.getState().openSaved({ ...emptySession(SESSION, "/repo"), readiness: "ready" })
  await renderComposer(store.getState().sessions[SESSION]!, store)

  await fireEvent.changeText(screen.getByTestId("prompt"), PROMPT)
  await fireEvent.press(screen.getByTestId("send"))
  expect(screen.getByTestId("held-prompts")).toHaveTextContent(PROMPT, { exact: false })
  expect(screen.getByTestId("held-status")).toHaveTextContent(WAITS_FOR_CONNECTION)
  expect(screen.getByTestId("prompt")).toHaveProp("value", "")

  await fireEvent.press(screen.getByTestId("held-edit"))
  expect(screen.queryByTestId("held-prompts")).toBeNull()
  expect(screen.getByTestId("prompt")).toHaveProp("value", PROMPT)
  expect(store.getState().outbox).toEqual([])
})

test("a second tap on Send before the screen catches up sends nothing more", async () => {
  const store = quietStore()
  store.getState().openSaved({ ...emptySession(SESSION, "/repo"), readiness: "ready" })
  await renderComposer(store.getState().sessions[SESSION]!, store)

  await fireEvent.changeText(screen.getByTestId("prompt"), PROMPT)
  const send = screen.getByTestId("send")
  await doubleTap(send)
  expect(store.getState().outbox.map((entry) => entry.text)).toEqual([PROMPT])
})

test("a prompt that may have gone out offers Resend and Cancel, and Resend lets it wait to go out", async () => {
  const store = quietStore()
  store.getState().openSaved({ ...emptySession(SESSION, "/repo"), readiness: "ready" })
  const draft = { text: PROMPT, attachments: [] }
  store.setState({ outbox: [{ sessionId: SESSION, promptId: "p1", messageId: "m1", text: PROMPT, content: [{ type: "text", text: PROMPT }], draft, createdAt: 1, sentOn: null, uncertain: true }] })
  await renderComposer(store.getState().sessions[SESSION]!, store)

  expect(screen.getByTestId("held-status")).toHaveTextContent(MAY_HAVE_BEEN_SENT)
  expect(screen.queryByTestId("held-edit")).toBeNull()
  await fireEvent.press(screen.getByTestId("held-resend"))
  expect(screen.getByTestId("held-status")).toHaveTextContent(WAITS_FOR_CONNECTION)
  expect(screen.getByTestId("held-edit")).toBeTruthy()
  expect(store.getState().outbox[0]!.uncertain).toBeUndefined()
})

test("Cancel drops a waiting prompt", async () => {
  const store = quietStore()
  store.getState().openSaved({ ...emptySession(SESSION, "/repo"), readiness: "ready" })
  await renderComposer(store.getState().sessions[SESSION]!, store)

  await fireEvent.changeText(screen.getByTestId("prompt"), PROMPT)
  await fireEvent.press(screen.getByTestId("send"))
  await fireEvent.press(screen.getByTestId("held-cancel"))
  expect(screen.queryByTestId("held-prompts")).toBeNull()
  expect(store.getState().outbox).toEqual([])
  expect(screen.getByTestId("prompt")).toHaveProp("value", "")
})

test("tapping a slash command completes the token under the cursor and keeps the rest", async () => {
  const store = quietStore()
  store.setState({ commands: { [SESSION]: [{ name: "compact", description: "Compact context" }] } })
  await renderComposer(session("ready"), store)
  const prompt = screen.getByTestId("prompt")
  await fireEvent.changeText(prompt, "/co later")
  await fireEvent(prompt, "selectionChange", { nativeEvent: { selection: { start: 3, end: 3 } } })
  await fireEvent.press(screen.getByRole("button", { name: "/compact" }))
  expect(store.getState().drafts[SESSION].text).toBe("/compact  later")
  expect(screen.queryByRole("button", { name: "/compact" })).toBeNull()
})

test("a mention can link a file under this cwd or insert a matching session", async () => {
  const store = quietStore()
  const tree = { root: "/repo", id: "tree", branch: null, main: true, sessions: [] }
  store.setState({
    projectTree: [{ root: tree.root, id: "project", name: "repo", sessions: [], worktrees: [tree] }],
    listed: [{ id: "other", title: "Fix docs", name: "other", cwd: tree.root }],
    findFiles: async () => ["app/docs.md", "elsewhere/docs.md"]
  })
  await renderComposer({ ...session("ready"), cwd: "/repo/app" }, store)
  const prompt = screen.getByTestId("prompt")
  await fireEvent.changeText(prompt, "Read @doc")
  const file = await screen.findByRole("button", { name: "docs.md" })
  expect(screen.queryByText("elsewhere/docs.md")).toBeNull()
  await fireEvent.press(file)
  expect(store.getState().drafts[SESSION]).toMatchObject({ text: "Read ", attachments: [{ block: { type: "resource_link", uri: "file:///repo/app/docs.md" } }] })
  await fireEvent.changeText(prompt, "Read @doc")
  await fireEvent.press(screen.getByRole("button", { name: "Fix docs" }))
  expect(store.getState().drafts[SESSION].text).toBe("Read @session:other ")
})

test("picking a photo attaches it without requesting camera access, and the strip removes it", async () => {
  const store = quietStore()
  jest.mocked(launchImageLibraryAsync).mockResolvedValue({ canceled: false, assets: [{ uri: URI, width: 1, height: 1, fileName: "diagram.png", mimeType: "image/png" }] })
  await renderComposer(session("ready"), store)
  await pick("Photos")
  const remove = await screen.findByRole("button", { name: "Remove diagram.png" })
  const editor = within(screen.getByTestId("composer-editor"))
  expect(editor.getByTestId("attachment-preview")).toHaveProp("source", { uri: "data:image/png;base64,YQ==" })
  expect(store.getState().drafts[SESSION].attachments).toMatchObject([{ kind: "image", mimeType: "image/png", data: "YQ==" }])
  expect(requestCameraPermissionsAsync).not.toHaveBeenCalled()
  expect(screen.getByTestId("send")).toBeEnabled()
  await fireEvent.press(remove)
  expect(editor.queryByTestId("attachment-preview")).toBeNull()
  expect(screen.queryByRole("button", { name: "Remove diagram.png" })).toBeNull()
  expect(screen.getByTestId("send")).toBeDisabled()
})

test("canceling the document picker or denying camera permission leaves the draft alone", async () => {
  const store = quietStore()
  const error = jest.spyOn(nativeNotifier, "error").mockImplementation(() => {})
  jest.mocked(getDocumentAsync).mockResolvedValue({ canceled: true, assets: null })
  jest.mocked(requestCameraPermissionsAsync).mockResolvedValue({ granted: false, status: "denied", expires: "never", canAskAgain: false } as Awaited<ReturnType<typeof requestCameraPermissionsAsync>>)
  await renderComposer(session("ready"), store)
  await pick("File")
  expect(error).not.toHaveBeenCalled()
  expect(requestCameraPermissionsAsync).not.toHaveBeenCalled()
  await pick("Camera")
  expect(error).toHaveBeenCalledWith(expect.stringContaining("camera access"))
  expect(launchCameraAsync).not.toHaveBeenCalled()
  expect(store.getState().drafts[SESSION]).toBeUndefined()
})

test("a picked file cannot exceed the shared draft's attachment count", async () => {
  const store = quietStore()
  const attachments = Array.from({ length: MAX_ATTACHMENTS }, (_, index): Attachment => ({ id: String(index), name: String(index), kind: "text", text: "a", size: 1 }))
  store.getState().setDraft(SESSION, { text: PROMPT, attachments })
  const error = jest.spyOn(nativeNotifier, "error").mockImplementation(() => {})
  jest.mocked(getDocumentAsync).mockResolvedValue({ canceled: false, assets: [{ uri: URI, name: "diagram.png", mimeType: "image/png", lastModified: 0 }] })
  await renderComposer(session("ready"), store)
  await pick("File")
  expect(error).toHaveBeenCalledWith(ATTACHMENTS_TOO_LARGE)
  expect(store.getState().drafts[SESSION]).toEqual({ text: PROMPT, attachments })
})

test("a multi-line paste folds into a chip under the box, a short insertion stays text, Backspace deletes the chip whole, and typing into a label makes it prose", async () => {
  const store = quietStore()
  await renderComposer(session("ready"), store)
  const prompt = screen.getByTestId("prompt")

  await fireEvent(prompt, "selectionChange", { nativeEvent: { selection: { start: 0, end: 0 } } })
  await fireEvent.changeText(prompt, PASTED)
  expect(store.getState().drafts[SESSION]).toEqual({ text: PASTED_LABEL, attachments: [], pastes: [{ id: 1, text: PASTED }] })
  expect(screen.getByRole("button", { name: CHIP_NAME })).toHaveTextContent("first line3 lines")

  await fireEvent.changeText(prompt, `${PASTED_LABEL} ok`)
  expect(store.getState().drafts[SESSION].text).toBe(`${PASTED_LABEL} ok`)
  expect(screen.getByRole("button", { name: CHIP_NAME })).toBeTruthy()

  await fireEvent.changeText(prompt, `${PASTED_LABEL.slice(0, -1)} ok`)
  expect(store.getState().drafts[SESSION].text).toBe(" ok")
  expect(screen.queryByRole("button", { name: CHIP_NAME })).toBeNull()

  await fireEvent.changeText(prompt, `${PASTED} ok`)
  const label = pasteLabel({ id: 2, text: PASTED })
  expect(store.getState().drafts[SESSION].text).toBe(`${label} ok`)
  await fireEvent.changeText(prompt, `${label.replace("#", "# ")} ok`)
  expect(store.getState().drafts[SESSION].text).toBe(`${label.replace("#", "# ")} ok`)
  expect(screen.queryByRole("button", { name: CHIP_NAME })).toBeNull()
})

async function openChip(store: AppStore, text = `${PROMPT} ${PASTED_LABEL}`, occurrence = 0) {
  store.getState().setDraft(SESSION, { text, attachments: [], pastes: [{ id: 1, text: PASTED }] })
  const rendered = await renderComposer(session("ready"), store)
  await fireEvent.press(screen.getAllByRole("button", { name: CHIP_NAME })[occurrence]!)
  expect(screen.getByTestId("paste-text")).toHaveProp("value", PASTED)
  return rendered
}

test("of two identical labels, the editor changes the one whose chip was tapped", async () => {
  const store = quietStore()
  await openChip(store, `${PASTED_LABEL} and ${PASTED_LABEL}`, 1)
  await fireEvent.press(screen.getByTestId("paste-remove"))
  expect(store.getState().drafts[SESSION].text).toBe(`${PASTED_LABEL} and `)
})

test("switching sessions while the editor is open closes it and leaves both drafts alone", async () => {
  const store = quietStore()
  const draft = { text: `${PROMPT} ${PASTED_LABEL}`, attachments: [], pastes: [{ id: 1, text: PASTED }] }
  store.getState().setDraft(OTHER_SESSION, draft)
  const { rerender } = await openChip(store)
  await rerender(composer({ ...session("ready"), id: OTHER_SESSION }, store))

  expect(screen.queryByTestId("paste-editor")).toBeNull()
  expect(store.getState().drafts[SESSION]).toEqual(draft)
  expect(store.getState().drafts[OTHER_SESSION]).toEqual(draft)
})

test("Save puts the edited text under a new label, and a blank edit cannot be saved", async () => {
  const store = quietStore()
  await openChip(store)
  await fireEvent.changeText(screen.getByTestId("paste-text"), " ")
  expect(screen.getByTestId("paste-save")).toBeDisabled()
  await fireEvent.changeText(screen.getByTestId("paste-text"), EDITED)
  await fireEvent.press(screen.getByTestId("paste-save"))

  expect(screen.queryByTestId("paste-editor")).toBeNull()
  expect(store.getState().drafts[SESSION].text).toBe(`${PROMPT} ${pasteLabel({ id: 2, text: EDITED })}`)
  expect(expandedText(store.getState().drafts[SESSION]).text).toBe(`${PROMPT} ${EDITED}`)
})

test("closing an edited paste asks first, and Keep editing keeps the edit", async () => {
  const store = quietStore()
  await openChip(store)
  await fireEvent.changeText(screen.getByTestId("paste-text"), EDITED)
  await fireEvent.press(screen.getByTestId("paste-cancel"))
  expect(screen.getByText(DISCARD_QUESTION)).toBeTruthy()

  await fireEvent.press(screen.getByTestId("paste-keep"))
  expect(screen.getByTestId("paste-text")).toHaveProp("value", EDITED)
  await fireEvent.press(screen.getByTestId("paste-cancel"))
  await fireEvent.press(screen.getByTestId("paste-discard"))
  expect(screen.queryByTestId("paste-editor")).toBeNull()
  expect(store.getState().drafts[SESSION].text).toBe(`${PROMPT} ${PASTED_LABEL}`)
})

test.each([
  { button: "paste-insert", text: `${PROMPT} ${PASTED}` },
  { button: "paste-remove", text: `${PROMPT} ` },
])("$button replaces the chip's label", async ({ button, text }) => {
  const store = quietStore()
  await openChip(store)
  await fireEvent.press(screen.getByTestId(button))

  expect(store.getState().drafts[SESSION].text).toBe(text)
  expect(screen.queryByRole("button", { name: CHIP_NAME })).toBeNull()
})

test.each([true, false])("PDF selection follows the session's advertised PDF support (%s)", async (supported) => {
  const store = quietStore()
  if (supported) store.setState({ serverFeatures: [PDF_FEATURE] })
  const error = jest.spyOn(nativeNotifier, "error").mockImplementation(() => {})
  jest.mocked(getDocumentAsync).mockResolvedValue({ canceled: false, assets: [{ uri: "file:///cache/plan.pdf", name: "plan.pdf", mimeType: "application/pdf", lastModified: 0 }] })
  await renderComposer(session("ready"), store)
  await pick("File")
  if (supported) {
    expect(store.getState().drafts[SESSION].attachments).toMatchObject([{ kind: "resource", block: { type: "resource", resource: { mimeType: "application/pdf", blob: "YQ==" } } }])
  } else {
    expect(error).toHaveBeenCalledWith(featureNotice([], PDF_FEATURE, "PDF attachments")!)
    expect(store.getState().drafts[SESSION]).toBeUndefined()
  }
})
