import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"
import { router } from "expo-router"
import { AccessibilityInfo } from "react-native"

import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { restoreText, REVERT_AT_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE } from "@/acp/controls"
import { delegationKey } from "@/chat/children/session"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { CITE_LABEL, CITE_REPLY, CITED_OUT_OF_VIEW } from "@/chat/cite-words"
import { decisionsLabel } from "@/chat/decisions"
import { toolKey } from "@/chat/draft"
import { reduce } from "@/chat/reducer"
import { COPY_LABELS, detailsLabel, EDIT_PROMPT, NESTED_NOTE, OPEN_SUBAGENT, PROMPT_ACTION_LABELS, REVERT_LABEL, revertTitle, ROW_LABELS, SENT_LABEL } from "@/chat/row-actions"
import type { TimelineRow } from "@/chat/timeline"
import { DETAIL_LABELS } from "@/chat/tools/model"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { TURN_LABELS } from "@/chat/turn/facts"
import type { ChatItem, Decision, ToolCallState, ToolItem } from "@/chat/types"
import { RESTORE_MODES } from "@/controls/model"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { messageCreatedAt } from "@/lib/typeid"
import type { ListedSession } from "@/sessions/api"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { MediaScopeContext } from "~/chat/media"
import { chatHref } from "~/navigation/routes"
import { REVEAL_PX, SWIPE_SLOP } from "~/chat/reveal"
import { TimelineItem } from "~/chat/rows"
import { RowSheet } from "~/chat/row-sheet"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { nativeNotifier } from "~/servers/notifier"
import { openStore, promptItem, SESSION, sessionWith } from "~/test/chat-session"
import { OPEN_FILE } from "~/workbench/open-file-action"
import { openSessionFile } from "~/workbench/open-file"

const FIRST_ID = "msg_01h455vb4pex5vsknk084sn02q"
const LAST_ID = "msg_01h455vb4pex5vsknk084sn02r"
const REPLY_ID = "msg_01h455vb4pex5vsknk084sn02s"
const FIRST = promptItem(FIRST_ID, "Find the failing test")
const LAST = promptItem(LAST_ID, "Fix it")
const REPLY: ChatItem = { type: "message", key: `agent:${REPLY_ID}`, role: "agent", text: "The parser drops the last token.", model: "opus" }
const ALL_FEATURES = [REWIND_FEATURE, RETRY_FEATURE, FORK_FEATURE, REVERT_FEATURE, REVERT_AT_FEATURE, UNREVERT_FEATURE]
const UNDONE = "Revert undone."
const PREFIX = "Read this log:\n"
const SENT = `${PREFIX}line one\n  line two`
const COMMAND = "cargo test"
const PRINTED = "test result: ok"
const READ_PATH = "src/lexer.rs"
const CHILD = "child-1"
const ROOT: RowScope = { sessionId: SESSION, callSessionId: SESSION, nested: false }
const IN_CHILD: RowScope = { ...ROOT, nested: true }
const GRANDCHILD = "grandchild-1"
const CHILD_SESSION = `${SESSION}/${CHILD}`
const IN_CHILD_SESSION: RowScope = { sessionId: SESSION, callSessionId: CHILD_SESSION, nested: true }
const QUIET: Decision = { subject: "reply", feature: "shell", label: "shell_effect", chip: "no matches", state: "quiet", details: [] }
const MEDIA = { session: SESSION, node: "local" as NodeId }
const ELSEWHERE: ListedSession = { id: "s-elsewhere", cwd: "/work/app", title: "Write the notes", name: "Write the notes", updatedAt: "2026-02-01T00:00:00Z" }
const TIME = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" })

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/workbench/open-file", () => ({ openSessionFile: jest.fn() }))
afterEach(() => { jest.restoreAllMocks(); jest.useRealTimers() })

function call(id: string, patch: Partial<ToolCallState>): ToolItem {
  return {
    type: "tool", key: toolKey(id), id, early: null,
    call: { title: id, toolName: "shell", kind: "execute", wire: { status: "completed", stage: null }, execution: "succeeded", provenance: "ordinary", content: [], rawInput: {}, rawOutput: undefined, subagentId: null, ...patch },
  }
}

const WINDOW_CARD = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Shell", window: true }
const SHELL = call("call-shell", { rawInput: { command: COMMAND }, rawOutput: PRINTED, durationMs: 2500 })
const RUNNING_SHELL = call("call-live", { rawInput: { command: COMMAND }, wire: { status: "in_progress", stage: null }, execution: "running", tail: PRINTED, startedAt: 1000, structured: { card: WINDOW_CARD } })
const READ = call("call-read", { toolName: "file_read", kind: "read", rawInput: { filePath: READ_PATH } })
const DELEGATION = call("call-task", { toolName: DELEGATING_TOOL, kind: "other" })

function storeWith(items: readonly ChatItem[], features: readonly string[] = ALL_FEATURES, patch = {}): AppStore {
  const session = sessionWith([FIRST, LAST], { delegations: { [DELEGATION.id!]: CHILD }, ...patch })
  return openStore({ ...session, entities: { ...session.entities, ...Object.fromEntries(items.map((item) => [item.key, item])) } }, features)
}

async function renderSheet(store: AppStore, key: string, { scope = ROOT as RowScope | null, label = ROW_LABELS.prompt as string } = {}) {
  const onClose = jest.fn()
  const open = jest.fn()
  await render(
    <StoreContext value={store}>
      <TranscriptContext value={fixedTranscript(store.getState().sessions[SESSION]!)}>
        <MediaScopeContext value={MEDIA}>
          <OpenSheet value={open}>
            <RowScopeContext value={scope}>
              <RowSheet target={{ kind: "item", key }} label={label} onClose={onClose} />
            </RowScopeContext>
          </OpenSheet>
        </MediaScopeContext>
      </TranscriptContext>
    </StoreContext>
  )
  return { onClose, open }
}

function shownActions(): string[] {
  return screen.queryAllByTestId(/^row-(edit|retry|forkBefore|fork|revert|undo)$/).map((button) => button.props.testID as string)
}

test.each([
  ["the last prompt", LAST.key, ["row-edit", "row-retry", "row-forkBefore", "row-revert"]],
  ["an earlier prompt", FIRST.key, ["row-edit", "row-forkBefore", "row-revert"]],
])("%s offers what the session lists, and Retry only on the last", async (_, key, expected) => {
  await renderSheet(storeWith([]), key)
  expect(shownActions()).toEqual(expected)
})

test("a prompt says when it was sent, and names itself by its first words", async () => {
  await renderSheet(storeWith([]), FIRST.key)
  expect(screen.getByText(SENT_LABEL)).toBeOnTheScreen()
  expect(screen.getByText(TIME.format(messageCreatedAt(FIRST_ID)!))).toBeOnTheScreen()
  expect(screen.getByText(`prompt · ${FIRST.text}`)).toBeOnTheScreen()
})

test("a prompt without session controls still copies pasted ranges as sent", async () => {
  const session = reduce(sessionWith(), [{ type: "update", update: {
    sessionUpdate: "user_message_chunk", messageId: LAST_ID,
    content: { type: "text", text: SENT, _meta: { caudra: { pasteRanges: [{ start: PREFIX.length, end: SENT.length }] } } },
  } }])
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  const { onClose } = await renderSheet(openStore(session, []), LAST.key)
  expect(shownActions()).toEqual([])
  await fireEvent.press(screen.getByRole("button", { name: COPY_LABELS.copy }))
  expect(setStringAsync).toHaveBeenCalledWith(SENT)
  expect(notice).toHaveBeenCalledWith("Copied")
  expect(onClose).toHaveBeenCalled()
})

test("a running session offers only the fork", async () => {
  await renderSheet(storeWith([], ALL_FEATURES, { turn: { promptId: null } }), LAST.key)
  expect(shownActions()).toEqual(["row-forkBefore"])
})

test("Edit asks first, then rewinds to before the prompt", async () => {
  const store = storeWith([])
  const rewindPrompt = jest.fn<AppState["rewindPrompt"]>(async () => {})
  store.setState({ rewindPrompt })
  const { onClose } = await renderSheet(store, FIRST.key)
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
  const store = storeWith([])
  const action = jest.fn(async (..._: unknown[]) => {})
  store.setState({ [method]: action })
  const { onClose } = await renderSheet(store, LAST.key)
  await fireEvent.press(screen.getByRole("button", { name: label }))
  expect(action.mock.calls).toEqual([args])
  expect(onClose).toHaveBeenCalled()
})

test("Revert sends the picked mode, and a preview keeps the sheet open with the owner's answer", async () => {
  const store = storeWith([])
  const revert = jest.fn<AppState["revert"]>(async () => "preview")
  store.setState({ revert })
  const { onClose } = await renderSheet(store, FIRST.key)
  await fireEvent.press(screen.getByRole("button", { name: PROMPT_ACTION_LABELS.revert }))
  expect(screen.getByText(revertTitle(true))).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("radio", { name: RESTORE_MODES.files }))
  await fireEvent.press(screen.getByRole("button", { name: REVERT_LABEL }))
  expect(revert).toHaveBeenCalledWith(SESSION, { messageId: FIRST_ID, role: "user" }, "files")
  expect(screen.getByText(restoreText("preview"))).toBeOnTheScreen()
  expect(onClose).not.toHaveBeenCalled()
})

test("an applied revert closes the sheet and offers Undo", async () => {
  const store = storeWith([])
  const unrevert = jest.fn<AppState["unrevert"]>(async () => UNDONE)
  store.setState({ revert: async () => "applied", unrevert })
  const undo = jest.spyOn(nativeNotifier, "undo").mockImplementation(() => undefined)
  const { onClose } = await renderSheet(store, FIRST.key)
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

test("a reply names its model, and Cite in composer quotes it into the draft", async () => {
  const store = storeWith([REPLY])
  const addContext = jest.fn<AppState["addContext"]>(() => true)
  store.setState({ addContext })
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  const { onClose } = await renderSheet(store, REPLY.key, { label: ROW_LABELS.reply })
  expect(screen.getByTestId("reply-sheet")).toBeOnTheScreen()
  expect(within(screen.getByTestId("row-facts")).getByText(TURN_LABELS.model)).toBeOnTheScreen()
  expect(shownActions()).toEqual(["row-fork", "row-revert"])
  await fireEvent.press(screen.getByRole("button", { name: CITE_LABEL }))
  expect(addContext).toHaveBeenCalledWith(SESSION, { label: CITE_REPLY, text: REPLY.type === "message" ? REPLY.text : "", source: { kind: "selection" } })
  expect(onClose).toHaveBeenCalled()
  expect(notice).toHaveBeenCalledWith(CITED_OUT_OF_VIEW)
})

test("Quote in another session adds a reply to the session picked and opens it", async () => {
  const store = storeWith([REPLY])
  store.setState({ listed: [ELSEWHERE] })
  const addContext = jest.fn<AppState["addContext"]>(() => true)
  store.setState({ addContext })
  const navigate = jest.spyOn(router, "navigate").mockImplementation(() => {})
  const { onClose } = await renderSheet(store, REPLY.key, { label: ROW_LABELS.reply })
  await fireEvent.press(screen.getByTestId("row-quote-elsewhere"))
  expect(screen.queryByTestId(`quote-session-${SESSION}`)).toBeNull()
  await fireEvent.press(await screen.findByTestId(`quote-session-${ELSEWHERE.id}`))
  expect(addContext).toHaveBeenCalledWith(ELSEWHERE.id, { label: CITE_REPLY, text: REPLY.type === "message" ? REPLY.text : "", source: { kind: "selection" } })
  expect(onClose).toHaveBeenCalled()
  expect(navigate).toHaveBeenCalledWith(chatHref(SELF_NODE, ELSEWHERE.id))
})

test("a command copies what it ran and what it printed, says how long it took, and forks or reverts at itself", async () => {
  const store = storeWith([SHELL])
  const revert = jest.fn<AppState["revert"]>(async () => "preview")
  store.setState({ revert })
  await renderSheet(store, SHELL.key, { label: COMMAND })
  expect(screen.getByTestId("tool-sheet")).toBeOnTheScreen()
  expect(within(screen.getByTestId("row-facts")).getByText(DETAIL_LABELS.took)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: COPY_LABELS.copyOutput }))
  expect(setStringAsync).toHaveBeenLastCalledWith(PRINTED)
  await fireEvent.press(screen.getByRole("button", { name: COPY_LABELS.copyCommand }))
  expect(setStringAsync).toHaveBeenLastCalledWith(COMMAND)
  expect(shownActions()).toEqual(["row-fork", "row-revert"])
  await fireEvent.press(screen.getByRole("button", { name: PROMPT_ACTION_LABELS.revert }))
  expect(screen.getByText(revertTitle(false))).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: REVERT_LABEL }))
  expect(revert).toHaveBeenCalledWith(SESSION, { toolCallId: SHELL.id }, "both")
})

test("a read opens its file in the editor", async () => {
  const store = storeWith([READ])
  const { onClose } = await renderSheet(store, READ.key, { label: READ_PATH })
  await fireEvent.press(screen.getByRole("button", { name: OPEN_FILE }))
  expect(openSessionFile).toHaveBeenCalledWith(store, SESSION, READ_PATH, undefined)
  expect(onClose).toHaveBeenCalled()
})

test("a delegating call opens the subagent it started", async () => {
  const { open } = await renderSheet(storeWith([DELEGATION]), DELEGATION.key, { label: DELEGATING_TOOL })
  await fireEvent.press(screen.getByRole("button", { name: OPEN_SUBAGENT }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: CHILD })
})

test.each([
  ["opens the child its own session started", { [delegationKey(SESSION, CHILD_SESSION, DELEGATION.id)]: GRANDCHILD }, GRANDCHILD],
  ["opens none where only the root's call of the same id started one", {}, null],
])("a delegating call in a child's conversation %s", async (_, scoped, opened) => {
  const store = storeWith([DELEGATION], ALL_FEATURES, { delegations: { [DELEGATION.id]: CHILD, ...scoped } })
  const { open } = await renderSheet(store, DELEGATION.key, { label: DELEGATING_TOOL, scope: IN_CHILD_SESSION })
  const button = screen.queryByRole("button", { name: OPEN_SUBAGENT })
  if (opened === null) return expect(button).toBeNull()
  await fireEvent.press(button!)
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: opened })
})

test("a task list opens the conversation of each agent task, and never a shell task's", async () => {
  const card = (kind: string, id: string) => ({
    kind, owner: null, task_id: id, invocation_id: `${id}-run`, call_id: `${id}-call`, root_call_id: `${id}-call`, label: id, state: "running",
    background: false, mode: "foreground", generation: 1, created_at: 0, updated_at: 0, result_truncated: false, reports_truncated: false,
  })
  const agent = card("agent", CHILD)
  const tasks = call("call-tasks", { toolName: "task", kind: "other", structured: { output: { Tasks: [card("shell", "shell-1"), agent] } } })
  const store = storeWith([tasks], ALL_FEATURES, { subagents: [{ id: CHILD, label: CHILD, state: "working", tokens: null, activity: null, error: null }] })
  const { open } = await renderSheet(store, tasks.key, { label: "task" })
  expect(screen.getAllByRole("button", { name: new RegExp(OPEN_SUBAGENT) })).toHaveLength(1)
  await fireEvent.press(screen.getByRole("button", { name: OPEN_SUBAGENT }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: CHILD, task: agent })
})

test.each([
  [FIRST, "your message"],
  [REPLY, "assistant reply"],
  [{ type: "message", role: "thought", key: "thought", text: "Thinking it over." } as const, "thinking"],
] as const)("opens review for a main chat message: %p", async (item, label) => {
  const { open, onClose } = await renderSheet(storeWith([item]), item.key)
  await fireEvent.press(screen.getByTestId("row-review"))
  expect(onClose).toHaveBeenCalled()
  expect(open).toHaveBeenCalledWith({ kind: "review", sessionId: SESSION, sources: [{ key: `${SESSION}:${item.key}`, label, text: item.text }] })
})

test("review separates the command from the loaded shell result", async () => {
  const { open } = await renderSheet(storeWith([SHELL]), SHELL.key)
  await fireEvent.press(screen.getByTestId("row-review"))
  expect(open).toHaveBeenCalledWith({ kind: "review", sessionId: SESSION, sources: [
    { key: `${SESSION}:${SHELL.key}:input`, label: "tool call", text: COMMAND },
    { key: `${SESSION}:${SHELL.key}:output`, label: "tool result", text: PRINTED, limited: true },
  ] })
})

test.each([
  ["a subagent's conversation", IN_CHILD],
  ["a side answer", null],
])("in %s, a row offers its copies but no fork, revert, edit or retry", async (_, scope) => {
  await renderSheet(storeWith([REPLY]), LAST.key, { scope })
  expect(screen.queryByTestId("row-review")).toBeNull()
  expect(shownActions()).toEqual([])
  expect(screen.queryByRole("button", { name: CITE_LABEL })).toBeNull()
  expect(screen.getByRole("button", { name: COPY_LABELS.copy })).toBeOnTheScreen()
  expect(screen.getByText(NESTED_NOTE)).toBeOnTheScreen()
})

function row(kind: TimelineRow["kind"], id: string): TimelineRow {
  return { kind, id, key: id, turn: "turn-0", size: kind, footer: null } as TimelineRow
}

async function renderRow(store: AppStore, shown: TimelineRow) {
  await render(
    <StoreContext value={store}>
      <TranscriptContext value={fixedTranscript(store.getState().sessions[SESSION]!)}>
        <RowScopeContext value={ROOT}>
          <TimelineItem row={shown} />
        </RowScopeContext>
      </TranscriptContext>
    </StoreContext>
  )
}

test.each([
  ["a long press on a prompt", "user-message", "prompt-sheet", row("prompt", LAST.key)],
  ["a long press on a call's line", "fold", "tool-sheet", row("tool", SHELL.key)],
])("%s opens its actions", async (_, pressed, sheet, shown) => {
  await renderRow(storeWith([SHELL]), shown)
  await fireEvent(screen.getByTestId(pressed), "longPress")
  expect(screen.getByTestId(sheet)).toBeOnTheScreen()
})

type Point = { x: number; y: number }

/** A one-finger touch that moved from `from` to `to` at `at`, as the responder system reports it. */
function touch(from: Point, to: Point, at: number) {
  const track = { touchActive: true, startPageX: 0, startPageY: 0, startTimeStamp: 0, previousPageX: from.x, previousPageY: from.y, previousTimeStamp: at - 1, currentPageX: to.x, currentPageY: to.y, currentTimeStamp: at }
  return { touchHistory: { numberActiveTouches: 1, indexOfSingleActiveTouch: 0, mostRecentTimeStamp: at, touchBank: [track] } }
}

/** Drags the row from where it rests by `by`, through the responder its swipe answers to, and lets go.
 * The handlers are called as the responder system calls them, as `fireEvent` skips responder
 * events on a view that does not claim the touch when it starts. */
async function drag(by: Point) {
  const rowView = screen.getByTestId("row-reveal")
  const start = { x: 0, y: 0 }
  rowView.props.onMoveShouldSetResponderCapture(touch(start, by, 1))
  const taken = rowView.props.onMoveShouldSetResponder(touch(start, by, 1)) as boolean
  if (taken) {
    await act(async () => {
      rowView.props.onResponderGrant(touch(start, start, 2))
      rowView.props.onResponderMove(touch(start, by, 3))
      rowView.props.onResponderRelease(touch(by, by, 4))
      jest.advanceTimersToNextFrame()
    })
  }
  return taken
}

test("a swipe shows the More button without acting on the row, and the button opens the same sheet", async () => {
  jest.useFakeTimers()
  const store = storeWith([REPLY])
  const forkSession = jest.fn<AppState["forkSession"]>()
  const revert = jest.fn<AppState["revert"]>()
  store.setState({ forkSession, revert })
  await renderRow(store, row("reply", REPLY.key))
  expect(screen.queryByRole("button", { name: detailsLabel(ROW_LABELS.reply) })).toBeNull()
  expect(await drag({ x: -REVEAL_PX, y: 0 })).toBe(true)
  const more = screen.getByRole("button", { name: detailsLabel(ROW_LABELS.reply) })
  expect(screen.queryByTestId("reply-sheet")).toBeNull()
  expect(forkSession).not.toHaveBeenCalled()
  expect(revert).not.toHaveBeenCalled()
  await fireEvent.press(more)
  expect(screen.getByTestId("reply-sheet")).toBeOnTheScreen()
  expect(forkSession).not.toHaveBeenCalled()
  expect(revert).not.toHaveBeenCalled()
})

/** The view that takes a move that started on the first of `path`, the views from the deepest out, as the
 * responder system asks: each view's capture from the outermost in, then each view from the deepest out. */
function claimant(path: readonly string[], by: Point): string | null {
  const moved = touch({ x: 0, y: 0 }, by, 1)
  const asks = (testID: string, phase: "onMoveShouldSetResponderCapture" | "onMoveShouldSetResponder") => screen.getByTestId(testID).props[phase]?.(moved) === true
  return [...path].reverse().find((testID) => asks(testID, "onMoveShouldSetResponderCapture")) ?? path.find((testID) => asks(testID, "onMoveShouldSetResponder")) ?? null
}

test("a sideways drag that starts in a shell's output box scrolls the box, never the row, and one on its line still shows More", async () => {
  jest.useFakeTimers()
  const sideways = { x: -REVEAL_PX, y: 0 }
  await renderRow(storeWith([RUNNING_SHELL]), row("tool", RUNNING_SHELL.key))
  const box = screen.getByTestId("output-box")
  expect(claimant(["output-box", "row-reveal"], sideways)).toBe("output-box")
  expect(box.props.onResponderGrant).toBeUndefined()
  expect(box.props.onResponderTerminationRequest()).toBe(true)
  expect(screen.queryByTestId("row-more")).toBeNull()
  expect(await drag(sideways)).toBe(true)
  expect(screen.getByTestId("row-more")).toBeOnTheScreen()
})

test("a vertical drag leaves the More button hidden", async () => {
  await renderRow(storeWith([REPLY]), row("reply", REPLY.key))
  expect(await drag({ x: -SWIPE_SLOP * 2, y: REVEAL_PX })).toBe(false)
  expect(screen.queryByRole("button", { name: detailsLabel(ROW_LABELS.reply) })).toBeNull()
  expect(screen.queryByTestId("reply-sheet")).toBeNull()
})

test("with a screen reader, every row offers its More button without a swipe, and links and chips stay reachable apart", async () => {
  jest.spyOn(AccessibilityInfo, "isScreenReaderEnabled").mockResolvedValue(true)
  const linked: ChatItem = { ...REPLY, text: "See [the parser](https://example.com/parser).", decisions: [QUIET] }
  await renderRow(storeWith([linked]), row("reply", linked.key))
  const more = await screen.findByRole("button", { name: detailsLabel(ROW_LABELS.reply) })
  expect(screen.getByTestId("agent-message")).toHaveProp("accessible", false)
  expect(screen.getByRole("button", { name: decisionsLabel([QUIET]) })).toBeOnTheScreen()
  expect(screen.getByText("the parser")).toBeOnTheScreen()
  await fireEvent.press(more)
  expect(screen.getByTestId("reply-sheet")).toBeOnTheScreen()
})

test("a call's line is a button a finger can hit", async () => {
  await renderRow(storeWith([SHELL]), row("tool", SHELL.key))
  const fold = screen.getAllByTestId("fold")[0]!
  expect(fold).toHaveProp("accessibilityRole", "button")
  expect(fold.props.className).toContain("min-h-11")
})

test("a call inside a batch offers the copies of its own input and output", async () => {
  const output = { Plain: { text: PRINTED } }
  const batch = call("batch-1", {
    toolName: "batch", kind: "other",
    structured: { output: { Batch: { entries: [{ tool: "shell", effect: "mutating", summary: COMMAND, status: "Success", raw_input: { command: COMMAND }, output }], text: "" } } },
  })
  await renderRow(storeWith([batch]), row("tool", batch.key))
  const nested = screen.getByTestId("nested-call")
  await fireEvent(within(nested).getAllByTestId("fold")[0], "longPress")
  expect(screen.queryByTestId("row-review")).toBeNull()
  expect(screen.getByTestId("tool-sheet")).toBeOnTheScreen()
  expect(shownActions()).toEqual([])
  await fireEvent.press(screen.getByRole("button", { name: COPY_LABELS.copyOutput }))
  expect(setStringAsync).toHaveBeenLastCalledWith(JSON.stringify(output, null, 2))
})
