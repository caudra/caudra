import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"
import { router } from "expo-router"
import { StyleSheet, View } from "react-native"

import type { ChangeView } from "@/acp/changes"
import type { ToolOutput } from "@/acp/structured"
import { EMPTY_THREAD } from "@/btw/reducer"
import { SUMMARY_CHARS } from "@/chat/budget"
import { LOAD_FULL } from "@/chat/deferred-output"
import { reduceChildren } from "@/chat/children/session"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { CHILD_DETAILS, conversationLabel, OPEN_CONVERSATION } from "@/chat/children/words"
import { FORMAT_FAILED, MORE_ROWS, ROW_BUDGET, showWhole } from "@/chat/json-tree-rows"
import { emptySession, reduce } from "@/chat/reducer"
import { TODO_STATUS_LABELS, TODO_TOOL } from "@/chat/todos/model"
import { ARGUMENTS, commandLine, INDEX_TRUNCATED, memorySearch, NOT_PICKED, noteTitle, PARSE_ERROR, PICKED, rangeLine, taskIds } from "@/chat/tools/bodies"
import { MAX_DIFF_CHARS, NOT_APPLIED, PROPOSED } from "@/chat/tools/edit"
import { STATE_LABELS as CALL_STATES } from "@/chat/tools/model"
import { moreEntries, PAGE_ENTRIES } from "@/chat/tools/output"
import { graphRowDetail, GREP_LINES } from "@/chat/tools/search"
import { SHOW_RAW, STDERR } from "@/chat/tools/shell"
import type { ChatEvent, ChatSession, Subagent } from "@/chat/types"
import { moreLabel } from "@/headless/clipped"
import { loadParser } from "@/highlight/languages"
import { STATE_LABELS } from "@/inbox/model"
import { SELF_NODE } from "@/lib/node"
import { LIST_FEATURE, stopTaskText } from "@/orchestration/model"
import { StoreContext, useApp, type AppState, type AppStore } from "@/store"
import { WATCH } from "@/watch/presentation"
import { BtwSheet } from "~/chat/btw-sheet"
import { ChildSheet } from "~/chat/child-sheet"
import { MediaScopeContext } from "~/chat/media"
import { MessageList } from "~/chat/message-list"
import { RowServices } from "~/chat/services"
import { OpenSheet, RowScopeContext, type ChatSheet, type RowScope } from "~/chat/sheets"
import { EVENT_DETAILS, LOAD_DETAILS } from "~/chat/rows"
import { CARD_BUDGET, FILE_PAGE, OPEN_FULL } from "~/chat/tools/edit"
import { JsonBlock } from "~/chat/tools/kit"
import { OutputView } from "~/chat/tools/output"
import { OPEN_IN_TASKS } from "~/chat/tools/task"
import { COPY_CODE } from "~/markdown/code-block"
import { changesHref, watchHref } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"
import { RUNNING, WORKER } from "~/test/commission"
import { COPY } from "~/ui/clipboard"
import { openSessionFile } from "~/workbench/open-file"

const ROOT: RowScope = { sessionId: SESSION, callSessionId: SESSION, nested: false }
const CHILD: Subagent = { id: "child-1", label: "Fix the parser", state: "working", tokens: null, activity: null, error: null }
const CHILD_SESSION = `${SESSION}/${CHILD.id}`
const CARD = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Tool" }
const WRITE_CARD = { ...CARD, write: true }
const BEFORE = "fn a() {}\nfn b() {}"
const AFTER = "fn a() {}\nfn bb() {}"
const EDIT_PATH = "src/lib.rs"
const VIEW: ChangeView = {
  before: BEFORE,
  after: AFTER,
  structure: {
    version: 1, engine: "line", stat: { added: 1, removed: 1 }, old_hash: "a".repeat(64), new_hash: "b".repeat(64), moves: [],
    hunks: [{ before_start: 1, after_start: 1, kind: "Edited", folds: [], rows: [["=", 1, 1], ["~", 2, 2, [], []]] }],
  },
}
const PATCH = "@@ -1 +1 @@\n-fn b() {}\n+fn bb() {}"
const FIRST_PATH = "src/first.rs"
const FIRST_PATCH = "@@ -1 +1 @@\n-fn zero() {}\n+fn first() {}"
const HUGE_LINE = 1_000_000
const MANY_FILES = 60
const LINES_PER_FILE = 100
const PRINTED = "Compiling caudra\n"
const RAW_OUT = "test result: ok"
const CHAINED_COMMAND = "cd web && bun install && bun run build"
const LAID_OUT_COMMAND = "cd web &&\n  bun install &&\n  bun run build"
const SNIPPET = "const n = await count({ open: true }); return n"
const LAID_OUT_SNIPPET = "const n = await count({ open: true });\nreturn n;"
const WARNING = "warning: unused import"
const FILTERED = "1 passed"
const UPDATE_TEXT = "the whole log so far"
const BACKGROUND_TASK = "shell-7"
const TASK_TAIL = "linking caudra"
const TASK_REPORT = "Finished release build"
const TASK_EXIT = "Exit 0"
const MANY_PRINTED = 12
const PAGED = "paged answer"
const DEFERRED_PAGE = JSON.stringify({ Plain: { text: PAGED } })
const CUT = 10
const HANDLE = "large"
const EVENT_ID = "event-1"
const PREVIEW_LOADED = "Preview loaded."
const QUESTION_HEADER = "Live check"
const PICKED_LABEL = "merge into main"
const OTHER_LABEL = "open a pull request"
const ASKED = { questions: [{ question: "Where should it land?", header: QUESTION_HEADER, options: [{ label: PICKED_LABEL, description: "" }, { label: OTHER_LABEL, description: "" }] }] }
const FENCED_PATCH = ["```diff", "--- a/src/lib.rs", "+++ b/src/lib.rs", "@@ -1 +1 @@", "-fn b() {}", "+fn bb() {}", "```"].join("\n")
const FENCE = /```/
const READ_START = 12
const READ_LINES = ["let a = 1", "let b = 2"]
const READ_TOTAL = 88
const SEARCHED = { entries: [{ path: EDIT_PATH, groups: [{ lines: [{ line_nr: 3, text: "follow the Follow button", is_match: true }, { line_nr: 4, text: "follow nothing", is_match: false }] }] }] }
const MCP_ANSWER = { blocks: [{ kind: "text", text: JSON.stringify({ issue: 42 }) }] }
const SHELL: Extract<ToolOutput, { Shell: unknown }>["Shell"] = {
  model_text: FILTERED, relative_workdir: ".", timeout_ms: 1000, duration_ms: 10, exit_code: 0, signal: null, timed_out: false, output_limit_exceeded: false,
  final_sequence: 1, stdout_utf8_bytes: RAW_OUT.length, stderr_utf8_bytes: WARNING.length, stdout: RAW_OUT, stderr: WARNING,
  stdout_capture_truncated: false, stderr_capture_truncated: false, stdout_preview_truncated: false, stderr_preview_truncated: false,
  stdout_redraws_collapsed: 0, stderr_redraws_collapsed: 0, filter: { stages: ["dedupe"], unfiltered_utf8_bytes: 100, filtered_utf8_bytes: 10 },
}

jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))
jest.mock("~/workbench/open-file", () => ({ openSessionFile: jest.fn(async () => {}) }))

/** A call id of each test's own, as rows keep whether they are open by id past the test that drew them. */
let call = ""
let calls = 0
beforeEach(() => {
  jest.clearAllMocks()
  call = `call-${++calls}`
})

const update = (sessionUpdate: string, fields: object): ChatEvent => ({ type: "update", update: { sessionUpdate, toolCallId: call, ...fields } as never })
const started = (toolName: string, card: object, fields: object = {}) => update("tool_call", { title: toolName, status: "in_progress", _meta: { caudra: { toolName, card } }, ...fields })
const ended = (output: object, status = "completed") => update("tool_call_update", { status, _meta: { caudra: { output } } })
const printed = (tail: string): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event: { type: "shellOutput", toolCallId: call, tail, bytes: tail.length } } as never })

function storeWith(session: ChatSession, features: readonly string[] = []): AppStore {
  const store = openStore(session, features)
  store.setState({ openChild: jest.fn<AppState["openChild"]>(), editDiff: jest.fn<AppState["editDiff"]>(async () => null) })
  return store
}

async function renderMain(store: AppStore, open: (sheet: ChatSheet) => void = jest.fn()) {
  await render(
    <StoreContext value={store}>
      <MediaScopeContext value={{ session: SESSION, node: SELF_NODE }}>
        <OpenSheet value={open}>
          <RowScopeContext value={ROOT}>
            <RowServices rootSessionId={SESSION} sessionId={SESSION}>
              <MessageList sessionId={SESSION} running={false} />
            </RowServices>
          </RowScopeContext>
        </OpenSheet>
      </MediaScopeContext>
    </StoreContext>
  )
}

async function renderAfter(events: readonly ChatEvent[]) {
  const store = storeWith(reduce(sessionWith(), events))
  await renderMain(store)
  return store
}

async function advance(store: AppStore, events: readonly ChatEvent[]) {
  await act(async () => store.setState({ sessions: { [SESSION]: reduce(sessionWith(), events) } }))
}

const rowFold = () => within(screen.getByTestId("tool-row")).getAllByTestId("fold")[0]
const nestedFold = () => within(screen.getByTestId("nested-call")).getAllByTestId("fold")[0]

/** The text an element draws, its own and its children's. */
function textOf(node: ReturnType<typeof screen.getByTestId>): string {
  return node.children.map((child) => (typeof child === "string" ? child : textOf(child))).join("")
}

/** The line of a fold titled `title`, whatever mark beside it says whether it is open. */
const foldTitled = (title: string) => screen.getByRole("button", { name: new RegExp(`${title.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`) })

/** The side sheet while the store says it is open. */
function SideSheet() {
  const open = useApp((state) => state.btwOpen)
  return open === null ? null : <BtwSheet sessionId={SESSION} ready />
}

test("an edit opens on its own with the server's diff, numbered line by line, and opens whole in the session's changes", async () => {
  const store = storeWith(reduce(sessionWith(), [started("file_edit", WRITE_CARD), ended({ Diff: { path: EDIT_PATH, before: BEFORE, after: AFTER, summary: PATCH } })]))
  store.setState({ editDiff: jest.fn<AppState["editDiff"]>(async () => VIEW) })
  await renderMain(store)
  expect(rowFold()).toBeExpanded()
  expect(store.getState().editDiff).toHaveBeenCalledWith(SESSION, { path: EDIT_PATH, before: BEFORE, after: AFTER })
  expect(await screen.findByTestId("diff-removed")).toHaveTextContent("2- fn b() {}")
  expect(screen.getByTestId("diff-added")).toHaveTextContent("2+ fn bb() {}")
  expect(screen.getByTestId("diff-context")).toHaveTextContent("1  fn a() {}")
  await fireEvent.press(screen.getByRole("button", { name: OPEN_FULL }))
  expect(router.push).toHaveBeenCalledWith(changesHref(SELF_NODE, SESSION))
})

test("a new file the server does not diff shows every line it holds as added, numbered from the first, and opens whole in the session's changes", async () => {
  await renderAfter([started("file_write", WRITE_CARD), ended({ WriteCode: { path: "src/new.rs", byte_count: 9, lines: ["one", "two"] } })])
  expect(rowFold()).toBeExpanded()
  expect(await screen.findAllByTestId("diff-added")).toHaveLength(2)
  expect(screen.getByText("9 bytes written")).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: OPEN_FULL }))
  expect(router.push).toHaveBeenCalledWith(changesHref(SELF_NODE, SESSION))
})

test("a new file of one huge line shows the start of it, says more is left, and still opens whole", async () => {
  const store = await renderAfter([started("file_write", WRITE_CARD), ended({ WriteCode: { path: "src/huge.rs", byte_count: HUGE_LINE, lines: ["x".repeat(HUGE_LINE)] } })])
  expect(await screen.findByText(`+ ${"x".repeat(CARD_BUDGET.lineChars)}`)).toBeOnTheScreen()
  expect(within(screen.getByTestId("diff-added")).getByTestId("line-cut")).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: moreLabel(1, false)! })).toBeOnTheScreen()
  expect(store.getState().editDiff).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: OPEN_FULL }))
  expect(router.push).toHaveBeenCalledWith(changesHref(SELF_NODE, SESSION))
})

test("a patch over many files shows a few of them, the card's lines and characters shared out among them", async () => {
  const files = Array.from({ length: MANY_FILES }, (_, file) => ({
    path: `src/f${file}.rs`, patch: Array.from({ length: LINES_PER_FILE }, (_, line) => `+line ${line} of file ${file}`).join("\n"), additions: LINES_PER_FILE, deletions: 0,
  }))
  await renderAfter([started("apply_patch", WRITE_CARD), ended({ Patch: { files } })])
  expect(await screen.findAllByTestId("file-change")).toHaveLength(FILE_PAGE)
  const lines = screen.getAllByTestId(/^diff-/)
  expect(lines.length).toBeLessThanOrEqual(CARD_BUDGET.lines)
  expect(lines.reduce((chars, line) => chars + textOf(line).length, 0)).toBeLessThanOrEqual(CARD_BUDGET.chars)
  expect(screen.getByRole("button", { name: moreEntries(MANY_FILES - FILE_PAGE) })).toBeOnTheScreen()
})

test("while the applied diff loads, each file keeps the patch it was proposed with, called proposed, though the files come back in another order", async () => {
  const proposed = [{ path: FIRST_PATH, patch: FIRST_PATCH, additions: 1, deletions: 1 }, { path: EDIT_PATH, patch: PATCH, additions: 1, deletions: 1 }]
  const preview = { preview: null, size: null, body: null, roster: null, todos: null, delegations: [], complete: true, patch: proposed }
  const drafting = [started("apply_patch", WRITE_CARD, { status: "pending", _meta: { caudra: { toolName: "apply_patch", card: WRITE_CARD, stage: "drafting", preview } } })]
  const store = storeWith(reduce(sessionWith(), drafting))
  store.setState({ editDiff: jest.fn<AppState["editDiff"]>(() => new Promise(() => {})) })
  await renderMain(store)
  await advance(store, [...drafting, ended({ Patch: { files: proposed.toReversed() } })])
  const [first, second] = screen.getAllByTestId("file-change")
  expect(first).toHaveTextContent(new RegExp(`^${EDIT_PATH}`))
  expect(within(first).getByTestId("diff-added")).toHaveTextContent("+fn bb() {}")
  expect(within(first).getByTestId("change-state")).toHaveTextContent(PROPOSED)
  expect(second).toHaveTextContent(new RegExp(`^${FIRST_PATH}`))
  expect(within(second).getByTestId("diff-added")).toHaveTextContent("+fn first() {}")
  expect(within(second).getByTestId("change-state")).toHaveTextContent(PROPOSED)
})

/** Proposes `a.rs` and `src/a.rs`, then applies them under absolute paths in
 * another order, in a session running where `cwd` says, the diff held pending. */
async function applyNested(cwd: string | null) {
  const proposed = [{ path: "a.rs", patch: FIRST_PATCH, additions: 1, deletions: 1 }, { path: "src/a.rs", patch: PATCH, additions: 1, deletions: 1 }]
  const preview = { preview: null, size: null, body: null, roster: null, todos: null, delegations: [], complete: true, patch: proposed }
  const drafting = [started("apply_patch", WRITE_CARD, { status: "pending", _meta: { caudra: { toolName: "apply_patch", card: WRITE_CARD, stage: "drafting", preview } } })]
  const session = (events: readonly ChatEvent[]) => reduce(sessionWith([], { cwd }), events)
  const store = storeWith(session(drafting))
  store.setState({ editDiff: jest.fn<AppState["editDiff"]>(() => new Promise(() => {})) })
  await renderMain(store)
  const applied = [{ ...proposed[1]!, path: "/repo/src/a.rs" }, { ...proposed[0]!, path: "/repo/a.rs" }]
  await act(async () => store.setState({ sessions: { [SESSION]: session([...drafting, ended({ Patch: { files: applied } })]) } }))
  return screen.getAllByTestId("file-change")
}

test("an applied path whose other candidate sits on a page not shown keeps no proposal by its tail", async () => {
  const filler = Array.from({ length: FILE_PAGE - 1 }, (_, file) => ({ path: `src/f${file}.rs`, patch: PATCH, additions: 1, deletions: 1 }))
  const proposed = [{ path: "a.rs", patch: FIRST_PATCH, additions: 1, deletions: 1 }, ...filler, { path: "src/a.rs", patch: PATCH, additions: 1, deletions: 1 }]
  const preview = { preview: null, size: null, body: null, roster: null, todos: null, delegations: [], complete: true, patch: proposed }
  const drafting = [started("apply_patch", WRITE_CARD, { status: "pending", _meta: { caudra: { toolName: "apply_patch", card: WRITE_CARD, stage: "drafting", preview } } })]
  const unknownCwd = (events: readonly ChatEvent[]) => reduce(sessionWith([], { cwd: null }), events)
  const store = storeWith(unknownCwd(drafting))
  store.setState({ editDiff: jest.fn<AppState["editDiff"]>(() => new Promise(() => {})) })
  await renderMain(store)
  const applied = [{ ...proposed.at(-1)!, path: "/repo/src/a.rs" }, ...filler, { ...proposed[0]!, path: "/repo/a.rs" }]
  await act(async () => store.setState({ sessions: { [SESSION]: unknownCwd([...drafting, ended({ Patch: { files: applied } })]) } }))
  const [moved, kept] = screen.getAllByTestId("file-change")
  expect(moved).toHaveTextContent(/^\/repo\/src\/a\.rs/)
  expect(within(moved).queryByTestId("diff-added")).toBeNull()
  expect(within(moved).getByTestId("diff-loading")).toBeOnTheScreen()
  expect(within(kept).getByTestId("change-state")).toHaveTextContent(PROPOSED)
})

test("a new file of a line exactly as long as the server diffs and then another is never diffed", async () => {
  const store = await renderAfter([started("file_write", WRITE_CARD), ended({ WriteCode: { path: "src/two.rs", byte_count: HUGE_LINE, lines: ["x".repeat(MAX_DIFF_CHARS), "y".repeat(HUGE_LINE)] } })])
  expect(await screen.findAllByTestId("diff-added")).toHaveLength(2)
  expect(store.getState().editDiff).not.toHaveBeenCalled()
})

test("an applied path that could be either of two proposed files shows the diff loading, never the other file's proposal", async () => {
  const [nested] = await applyNested(null)
  expect(nested).toHaveTextContent(/^\/repo\/src\/a\.rs/)
  expect(within(nested).queryByTestId("diff-added")).toBeNull()
  expect(within(nested).getByTestId("diff-loading")).toBeOnTheScreen()
})

test("applied paths read against the session's working directory each keep their own proposal", async () => {
  const [nested, top] = await applyNested("/repo")
  expect(within(nested).getByTestId("diff-added")).toHaveTextContent("+fn bb() {}")
  expect(within(top).getByTestId("diff-added")).toHaveTextContent("+fn first() {}")
  expect(within(top).getByTestId("change-state")).toHaveTextContent(PROPOSED)
})

test("a patch the model writes shows as proposed, and as not applied once its call failed, never asking for a diff", async () => {
  const preview = { preview: null, size: null, body: null, roster: null, todos: null, delegations: [], complete: false, patch: [{ path: EDIT_PATH, patch: PATCH, additions: 1, deletions: 1 }] }
  const drafting = [started("apply_patch", WRITE_CARD, { status: "pending", _meta: { caudra: { toolName: "apply_patch", card: WRITE_CARD, stage: "drafting", preview } } })]
  const store = await renderAfter(drafting)
  expect(rowFold()).toBeExpanded()
  expect(screen.getByTestId("change-state")).toHaveTextContent(PROPOSED)
  expect(screen.getByTestId("diff-removed")).toHaveTextContent("-fn b() {}")
  await advance(store, [...drafting, update("tool_call_update", { status: "failed" })])
  expect(screen.getByTestId("change-state")).toHaveTextContent(NOT_APPLIED)
  expect(store.getState().editDiff).not.toHaveBeenCalled()
})

test("a finished shell is a line that opens to its command and what the model read, with what it printed a tap away, stdout and stderr apart", async () => {
  await renderAfter([started("shell", CARD, { rawInput: { command: "cargo test" } }), ended({ Shell: SHELL })])
  expect(rowFold()).toBeCollapsed()
  await fireEvent.press(rowFold())
  expect(screen.getByTestId("tool-row")).toHaveTextContent(/cargo test/)
  expect(screen.getByText(FILTERED)).toBeOnTheScreen()
  expect(screen.queryByText(RAW_OUT)).toBeNull()
  await fireEvent.press(screen.getByRole("button", { name: SHOW_RAW }))
  expect(screen.getByText(RAW_OUT)).toBeOnTheScreen()
  expect(within(screen.getByLabelText(STDERR)).getByText(WARNING)).toBeOnTheScreen()
})

test("a shell's command shows laid out for reading and copies as written", async () => {
  await renderAfter([started("shell", CARD, { rawInput: { command: CHAINED_COMMAND } }), ended({ Shell: SHELL })])
  await fireEvent.press(rowFold())
  expect(screen.getByText(LAID_OUT_COMMAND, { normalizer: (text) => text })).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: COPY_CODE }))
  expect(setStringAsync).toHaveBeenCalledWith(CHAINED_COMMAND)
})

test("a snippet shows as the server laid it out and copies as written", async () => {
  const output = { Code: { code: SNIPPET, outcome: { status: "completed" } } }
  await renderAfter([started("code", CARD), update("tool_call_update", { status: "completed", _meta: { caudra: { output, laidOut: { [SNIPPET]: LAID_OUT_SNIPPET } } } })])
  if (!rowFold().props.accessibilityState?.expanded) await fireEvent.press(rowFold())
  expect(screen.getByText(LAID_OUT_SNIPPET, { normalizer: (text) => text })).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: COPY_CODE }))
  expect(setStringAsync).toHaveBeenCalledWith(SNIPPET)
})

test("a running shell opens on its own to one box of what it prints, never the text its updates carry, and keeps that box once it ends", async () => {
  const sent = { content: [{ type: "content", content: { type: "text", text: UPDATE_TEXT } }] }
  const running = [started("shell", { ...CARD, window: true }, { rawInput: { command: "cargo build" }, ...sent }), printed(PRINTED)]
  const store = await renderAfter(running)
  expect(rowFold()).toBeExpanded()
  const box = screen.getByTestId("output-box")
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(PRINTED.trim())
  expect(screen.queryByText(new RegExp(UPDATE_TEXT))).toBeNull()
  await advance(store, [...running, ended({ Shell: SHELL })])
  expect(rowFold()).toBeExpanded()
  expect(screen.getByTestId("output-box")).toBe(box)
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(FILTERED)
  await fireEvent.press(screen.getByTestId("output-box-raw"))
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(new RegExp(`^${RAW_OUT}\\s+${WARNING}$`))
})

test("a shell moved to the background keeps its box, showing what its task prints, then its report and how the task ended", async () => {
  const running = [started("shell", { ...CARD, window: true }, { rawInput: { command: "cargo build" } }), printed(PRINTED)]
  const moved = [...running, update("tool_call_update", { status: "completed" })]
  const store = await renderAfter(running)
  const box = screen.getByTestId("output-box")
  const taskOutputs = { [BACKGROUND_TASK]: { invocationId: "inv", toolCallId: call, tail: TASK_TAIL, bytes: TASK_TAIL.length } }
  await act(async () => store.setState({ sessions: { [SESSION]: { ...reduce(sessionWith(), moved), taskOutputs } } }))
  await waitFor(() => expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(TASK_TAIL))
  expect(screen.getByTestId("output-box")).toBe(box)
  expect(screen.getByTestId("output-box-status")).toHaveTextContent(new RegExp(`^${CALL_STATES.running}`))
  const report = { sessionId: SESSION, taskId: BACKGROUND_TASK, toolCallId: call, command: "cargo build", state: "completed", exitCode: 0, output: TASK_REPORT }
  const reported = reduce(sessionWith(), moved)
  const entities = { ...reported.entities, [`task:${BACKGROUND_TASK}`]: { type: "task" as const, key: `task:${BACKGROUND_TASK}`, task: report } }
  await act(async () => store.setState({ sessions: { [SESSION]: { ...reported, entities } } }))
  await waitFor(() => expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(TASK_REPORT))
  expect(screen.getByTestId("output-box")).toBe(box)
  expect(screen.getByTestId("output-box-status")).toHaveTextContent(new RegExp(`^${TASK_EXIT}`))
})

test("a shell that ended in view keeps its box, its height and its result when a read joins its group", async () => {
  const many = Array.from({ length: MANY_PRINTED }, (_, index) => `step ${index}`).join("\n")
  const running = [started("shell", { ...CARD, window: true }, { rawInput: { command: "cargo build" } }), printed(many)]
  const settled = [...running, ended({ Shell: SHELL })]
  const store = await renderAfter(running)
  const box = screen.getByTestId("output-box")
  const height = StyleSheet.flatten(screen.getByTestId("output-box-scroll").props.style).height
  await advance(store, settled)
  expect(screen.queryByTestId("work-group")).toBeNull()
  const read = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: `${call}-read`, title: "file_read", status: "in_progress", _meta: { caudra: { toolName: "file_read", card: CARD } } } } as ChatEvent
  await advance(store, [...settled, read])
  expect(screen.getByTestId("work-group")).toBeOnTheScreen()
  expect(screen.getByTestId("output-box")).toBe(box)
  expect(screen.getByTestId("output-box-scroll")).toHaveStyle({ height })
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(FILTERED)
})

test("a markdown answer reads as markdown once opened", async () => {
  await renderAfter([started("web_search", CARD), ended({ Markdown: { text: "Use **bold** words" } })])
  await fireEvent.press(rowFold())
  expect(screen.getByText("bold")).toBeOnTheScreen()
  expect(screen.queryByText(/\*\*/)).toBeNull()
})

test("a todo list opens on its own to its steps, each beside its status", async () => {
  await renderAfter([started(TODO_TOOL, CARD), ended({ TodoList: [{ content: "Read the lexer", status: "completed", priority: "high" }, { content: "Fix the parser", status: "in_progress", priority: "high" }] })])
  expect(rowFold()).toBeExpanded()
  expect(within(screen.getByTestId("todo-body")).getByLabelText(`${TODO_STATUS_LABELS.in_progress}: Fix the parser`)).toBeOnTheScreen()
})

const deferredCall = () => [started("file_read", { ...CARD, collapsed: true }), ended({ deferred: true, bytes: DEFERRED_PAGE.length, handle: HANDLE })]

/** Serves `text` in two pages, the first `CUT` bytes long. */
const pagedOutput = (text = DEFERRED_PAGE) =>
  jest.fn<AppState["outputPage"]>(async (_session, _id, handle, offset) => {
    const next = offset === 0 ? CUT : null
    return { handle, bytes: text.length, offset, nextOffset: next, text: text.slice(offset, next ?? undefined) }
  })

function inChild(events: readonly ChatEvent[]): ChatSession {
  const shown = events.map((event): ChatEvent => ({ type: "child", subagentId: CHILD.id, event }))
  return reduceChildren(reduce(sessionWith([], { subagents: [{ ...CHILD, childSessionId: CHILD_SESSION }] }), shown), shown, null, true)
}

test.each<[string, string, (outputPage: AppState["outputPage"]) => Promise<unknown>]>([
  ["the chat", SESSION, async (outputPage) => {
    const store = storeWith(reduce(sessionWith(), deferredCall()))
    store.setState({ outputPage })
    await renderMain(store)
  }],
  ["a subagent's conversation", CHILD_SESSION, async (outputPage) => {
    const store = storeWith(inChild(deferredCall()))
    store.setState({ outputPage })
    await render(<StoreContext value={store}><ChildSheet sessionId={SESSION} subagentId={CHILD.id} ready onClose={jest.fn()} /></StoreContext>)
  }],
  ["a side answer", SESSION, async (outputPage) => {
    const store = storeWith(sessionWith())
    const answer = reduce(emptySession(SESSION, null), deferredCall())
    store.setState({ outputPage, btwOpen: SESSION, btwThreads: { [SESSION]: { ...EMPTY_THREAD, exchanges: [{ key: "aside-1", question: "What is in it?", asideId: "aside-1", answer, outcome: "answered" }] } } })
    await render(<StoreContext value={store}><BtwSheet sessionId={SESSION} ready /></StoreContext>)
  }],
])("an output too large to send in %s previews its first page and loads the rest from %s", async (_, session, shown) => {
  const outputPage = pagedOutput()
  await shown(outputPage)
  await fireEvent.press(rowFold())
  expect(await screen.findByTestId("deferred-preview")).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: LOAD_FULL }))
  expect(await screen.findByText(PAGED)).toBeOnTheScreen()
  expect(outputPage.mock.calls).toEqual([[session, call, HANDLE, 0], [session, call, HANDLE, CUT]])
})

const deferred = (text: string) => ({ deferred: true, bytes: text.length, handle: HANDLE })

async function loadFull(text: string, events: readonly ChatEvent[], session = sessionWith()) {
  const store = storeWith(reduce(session, events))
  store.setState({ outputPage: pagedOutput(text) })
  await renderMain(store)
  if (!rowFold().props.accessibilityState?.expanded) await fireEvent.press(rowFold())
  await fireEvent.press(await screen.findByRole("button", { name: LOAD_FULL }))
  return store
}

test("an edit too large to send that failed loads as not applied, never asking for a diff", async () => {
  const text = JSON.stringify({ Diff: { path: EDIT_PATH, before: BEFORE, after: AFTER, summary: PATCH } })
  const store = await loadFull(text, [started("file_edit", WRITE_CARD), ended(deferred(text), "failed")])
  expect(await screen.findByTestId("change-state")).toHaveTextContent(NOT_APPLIED)
  expect(screen.getByTestId("diff-removed")).toHaveTextContent("-fn b() {}")
  expect(store.getState().editDiff).not.toHaveBeenCalled()
})

test("a proposed patch too large to send loads as the patch it proposes, not applied once its call failed", async () => {
  const text = JSON.stringify({ preview: null, size: null, body: null, roster: null, todos: null, delegations: [], complete: true, patch: [{ path: EDIT_PATH, patch: PATCH, additions: 1, deletions: 1 }] })
  const drafting = started("apply_patch", WRITE_CARD, { status: "pending", _meta: { caudra: { toolName: "apply_patch", card: WRITE_CARD, stage: "drafting", preview: deferred(text) } } })
  await loadFull(text, [drafting, update("tool_call_update", { status: "failed" })])
  expect(await screen.findByTestId("change-state")).toHaveTextContent(NOT_APPLIED)
  expect(screen.getByTestId("diff-added")).toHaveTextContent("+fn bb() {}")
  expect(screen.queryByText(PREVIEW_LOADED)).toBeNull()
})

test("a batch too large to send loads with its calls run by it, so a child one of them started opens from under it", async () => {
  const entry = { tool: DELEGATING_TOOL, effect: "orchestrator", summary: CHILD.label, status: "Success" }
  const text = JSON.stringify({ Batch: { entries: [entry], text: "" } })
  await loadFull(text, [started("batch", CARD), ended(deferred(text))], sessionWith([], { subagents: [CHILD], delegations: { [`${call}:0`]: CHILD.id } }))
  expect(await screen.findByRole("button", { name: conversationLabel(CHILD.label) })).toBeOnTheScreen()
})

const WRITTEN = { WriteCode: { path: "src/new.rs", byte_count: 3, lines: ["one"] } }
const nestedWrite = { tool: "file_write", effect: "mutating", summary: "src/new.rs", status: "Success", output: WRITTEN }

test("a file a batch wrote before the batch was stopped shows as written, its diff asked for and open in the session's changes", async () => {
  const store = await renderAfter([started("batch", CARD), ended({ Batch: { entries: [nestedWrite], text: "" } }, "failed")])
  if (!rowFold().props.accessibilityState?.expanded) await fireEvent.press(rowFold())
  const nested = screen.getByTestId("nested-call")
  if (!nestedFold().props.accessibilityState?.expanded) await fireEvent.press(nestedFold())
  expect(within(nested).queryByTestId("change-state")).toBeNull()
  expect(within(nested).getByRole("button", { name: OPEN_FULL })).toBeOnTheScreen()
  expect(store.getState().editDiff).toHaveBeenCalledWith(SESSION, { path: "src/new.rs", before: "", after: "one" })
})

test("a call inside a batch keeps whether the reader opened it once the batch is closed and opened again", async () => {
  await renderAfter([started("batch", CARD), ended({ Batch: { entries: [nestedWrite], text: "" } })])
  if (!rowFold().props.accessibilityState?.expanded) await fireEvent.press(rowFold())
  const opened = !!nestedFold().props.accessibilityState?.expanded
  await fireEvent.press(nestedFold())
  await fireEvent.press(rowFold())
  await fireEvent.press(rowFold())
  expect(!!nestedFold().props.accessibilityState?.expanded).toBe(!opened)
})

test("folding a side answer's call leaves the chat's call of the same id open, and stays folded once the sheet opens again", async () => {
  const events = [started("file_write", WRITE_CARD), ended(WRITTEN)]
  const store = storeWith(reduce(sessionWith(), events))
  const answer = reduce(emptySession(SESSION, null), events)
  store.setState({ btwOpen: SESSION, btwThreads: { [SESSION]: { ...EMPTY_THREAD, exchanges: [{ key: "aside-1", question: "What did it write?", asideId: "aside-1", answer, outcome: "answered" }] } } })
  await render(
    <StoreContext value={store}>
      <RowServices rootSessionId={SESSION} sessionId={SESSION}>
        <View testID="main">
          <MessageList sessionId={SESSION} running={false} />
        </View>
      </RowServices>
      <SideSheet />
    </StoreContext>
  )
  const fold = (where: string) => within(within(screen.getByTestId(where)).getByTestId("tool-row")).getAllByTestId("fold")[0]
  expect(fold("btw-sheet")).toBeExpanded()
  await fireEvent.press(fold("btw-sheet"))
  expect(fold("btw-sheet")).toBeCollapsed()
  expect(fold("main")).toBeExpanded()
  await act(async () => store.setState({ btwOpen: null }))
  expect(screen.queryByTestId("btw-sheet")).toBeNull()
  await act(async () => store.setState({ btwOpen: SESSION }))
  expect(fold("btw-sheet")).toBeCollapsed()
  expect(fold("main")).toBeExpanded()
})

test("an event too large to send loads its details from the session it belongs to once asked", async () => {
  const event = JSON.stringify({ type: "goal_deferred", active_background_tasks: 1 })
  const outputPage = pagedOutput(event)
  const store = storeWith(reduce(sessionWith(), [{ type: "structured", notification: { sessionId: SESSION, runId: 1, eventId: EVENT_ID, event: deferred(event) } } as never]))
  store.setState({ outputPage })
  await renderMain(store)
  expect(screen.getByText(EVENT_DETAILS)).toBeOnTheScreen()
  expect(outputPage).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: LOAD_DETAILS }))
  expect(await screen.findByTestId("deferred-preview")).toBeOnTheScreen()
  expect(outputPage).toHaveBeenCalledWith(SESSION, EVENT_ID, HANDLE, 0)
})

/** Opens the row's body where it starts folded. */
async function openRow() {
  if (!rowFold().props.accessibilityState?.expanded) await fireEvent.press(rowFold())
}

const answered = () => [started("question", CARD, { rawInput: ASKED }), ended({ Answers: [{ header: QUESTION_HEADER, labels: [PICKED_LABEL] }] })]

test.each<[string, (events: readonly ChatEvent[]) => Promise<unknown>]>([
  ["the chat", (events) => renderAfter(events)],
  ["a subagent's conversation", async (events) => {
    await render(<StoreContext value={storeWith(inChild(events))}><ChildSheet sessionId={SESSION} subagentId={CHILD.id} ready onClose={jest.fn()} /></StoreContext>)
  }],
  ["a side answer", async (events) => {
    const store = storeWith(sessionWith())
    store.setState({ btwOpen: SESSION, btwThreads: { [SESSION]: { ...EMPTY_THREAD, exchanges: [{ key: "aside-1", question: "Did it ask?", asideId: "aside-1", answer: reduce(emptySession(SESSION, null), events), outcome: "answered" }] } } })
    await render(<StoreContext value={store}><BtwSheet sessionId={SESSION} ready /></StoreContext>)
  }],
])("answers in %s show the question and its options with the pick marked, never the JSON", async (_, shown) => {
  await shown(answered())
  await openRow()
  expect(screen.getByTestId("answered-question")).toHaveTextContent(new RegExp(`^${QUESTION_HEADER}`))
  expect(screen.getByLabelText(`${PICKED}: ${PICKED_LABEL}`)).toBeOnTheScreen()
  expect(screen.getByLabelText(`${NOT_PICKED}: ${OTHER_LABEL}`)).toBeOnTheScreen()
  expect(screen.queryByText(/"Answers"|"labels"/)).toBeNull()
})

test("a call an agent answered with fenced text and no structured output shows a code block, without the fences", async () => {
  await renderAfter([update("tool_call", { title: "Edit", status: "completed", content: [{ type: "content", content: { type: "text", text: FENCED_PATCH } }] })])
  await openRow()
  expect(screen.getByText("+fn bb() {}")).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: COPY_CODE })).toBeOnTheScreen()
  expect(screen.queryByText(FENCE)).toBeNull()
})

test("a diff an agent sent as plain content shows as an edit card's lines, removed beside added", async () => {
  await renderAfter([update("tool_call", { title: "Edit", status: "completed", content: [{ type: "diff", path: EDIT_PATH, oldText: BEFORE, newText: AFTER }] })])
  await openRow()
  const diff = screen.getByTestId("content-diff")
  expect(diff).toHaveTextContent(new RegExp(`^${EDIT_PATH}`))
  expect(within(diff).getByTestId("diff-context")).toHaveTextContent("fn a() {}")
  expect(within(diff).getByTestId("diff-removed")).toHaveTextContent("-fn b() {}")
  expect(within(diff).getByTestId("diff-added")).toHaveTextContent("+fn bb() {}")
})

test("a read names the range it covers and numbers its lines from where it starts", async () => {
  await loadParser("rust")
  await renderAfter([started("file_read", CARD), ended({ ReadCode: { path: EDIT_PATH, start_line: READ_START, lines: READ_LINES, total_lines: READ_TOTAL, instructions: null } })])
  await openRow()
  expect(screen.getByText(rangeLine(READ_START, READ_LINES.length, READ_TOTAL))).toBeOnTheScreen()
  expect(screen.getByTestId("code-line-numbers")).toHaveTextContent(new RegExp(`^${READ_START}\\s+${READ_START + 1}$`))
  expect(screen.getByText(READ_LINES.join("\n"))).toBeOnTheScreen()
})

test("a search counts its matches and marks what a case-blind pattern found on matching lines only", async () => {
  await renderAfter([started("file_grep", CARD, { rawInput: { pattern: "(?i)FOLLOW" } }), ended({ GrepResult: SEARCHED })])
  await openRow()
  expect(screen.getByTestId("search-counts")).toHaveTextContent("1 match in 1 file")
  expect(within(screen.getByTestId("grep-hit")).getAllByTestId("grep-mark").map(textOf)).toEqual(["follow", "Follow"])
  expect(within(screen.getByTestId("grep-context")).queryByTestId("grep-mark")).toBeNull()
})

test("an MCP answer shows its arguments and the JSON it answered with pretty printed", async () => {
  await renderAfter([started("mcp_tool", CARD, { rawInput: { query: "open issues" } }), ended({ Mcp: MCP_ANSWER })])
  await openRow()
  expect(screen.getByText(ARGUMENTS)).toBeOnTheScreen()
  expect(within(screen.getByTestId("mcp-text")).getByText(/"issue": 42/)).toBeOnTheScreen()
})

const INDEX_PATH = "/repo/src"
const DIRECTORY_INDEX = { path: INDEX_PATH, relative_path: "src", truncated: true, kind: "directory", total_count: 2, listing: "", entries: [{ name: "parse", kind: "directory" }, { name: "main.rs", kind: "file" }] }
const OUTLINE_LINE = "fn main()"
const OUTLINE_START = 5
const FILE_INDEX = {
  path: EDIT_PATH, relative_path: EDIT_PATH, truncated: false, kind: "file", language: "rust", skeleton: "", source_line_count: 9, parse_error: true,
  lines: [{ output_line: 1, text: OUTLINE_LINE, semantic: "Item", body: null, source_range: { start_line: OUTLINE_START, end_line: 9 } }],
}

test("a directory index lists its entries, directories marked, and says it was cut short", async () => {
  await renderAfter([started("file_index", CARD), ended({ Index: DIRECTORY_INDEX })])
  await openRow()
  expect(screen.getByText(INDEX_PATH)).toBeOnTheScreen()
  expect(within(screen.getByTestId("index-entries")).getByText("parse/")).toBeOnTheScreen()
  expect(within(screen.getByTestId("index-entries")).getByText("main.rs")).toBeOnTheScreen()
  expect(screen.getByText(INDEX_TRUNCATED)).toBeOnTheScreen()
})

test("a file index opens each outline line where its source starts and says what it could not parse", async () => {
  const store = await renderAfter([started("file_index", CARD), ended({ Index: FILE_INDEX })])
  await openRow()
  expect(screen.getByText(PARSE_ERROR)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("link", { name: OUTLINE_LINE }))
  expect(openSessionFile).toHaveBeenCalledWith(store, SESSION, EDIT_PATH, OUTLINE_START)
})

const GRAPH_ROW = { name: "parse", kind: "function", path: EDIT_PATH, line_start: 3, line_end: 9, inbound: 2, outbound: 1, test_scope: false }

test("a source graph lists each symbol, opening where it is defined, and numbers the source it read", async () => {
  const graph = { headline: "1 symbol", footer: "Counts are floors.", rows: [GRAPH_ROW], source: { path: EDIT_PATH, kind: "function", line_start: GRAPH_ROW.line_start, lines: ["fn parse() {}"] } }
  const store = await renderAfter([started("source_code_refs", CARD), ended({ SourceCodeGraph: graph })])
  await openRow()
  const row = screen.getByTestId("graph-row")
  expect(within(row).getByText(graphRowDetail(GRAPH_ROW))).toBeOnTheScreen()
  expect(screen.getByTestId("code-line-numbers")).toHaveTextContent(String(GRAPH_ROW.line_start))
  expect(screen.getByText(graph.footer)).toBeOnTheScreen()
  await fireEvent.press(within(row).getByRole("link", { name: GRAPH_ROW.name }))
  expect(openSessionFile).toHaveBeenCalledWith(store, SESSION, EDIT_PATH, GRAPH_ROW.line_start)
})

const TASK = {
  kind: "agent", owner: null, task_id: CHILD.id, invocation_id: "inv-1", call_id: "call-a", root_call_id: "root-1", label: "Fix the lexer", state: "running", background: false, mode: "foreground",
  generation: 1, created_at: 1, updated_at: 2, result_preview: "Lexed **all** tokens", result_truncated: false, reports_truncated: false,
}

test("a task a tool listed opens in Tasks and in its conversation, and stops through the session while it runs", async () => {
  const store = storeWith(reduce(sessionWith([], { subagents: [CHILD] }), [started("task_list", CARD), ended({ Tasks: [TASK] })]), [LIST_FEATURE])
  const stopChild = jest.fn<AppState["stopChild"]>(async () => {})
  store.setState({ stopChild })
  const open = jest.fn()
  await renderMain(store, open)
  await openRow()
  const card = screen.getByTestId("task-card")
  expect(within(card).getByTestId("task-latest")).toHaveTextContent(TASK.result_preview)
  expect(within(card).queryByText(taskIds(TASK))).toBeNull()
  await fireEvent.press(within(card).getByRole("button", { name: CHILD_DETAILS }))
  expect(within(card).getByText(taskIds(TASK))).toBeOnTheScreen()
  expect(within(card).getByText("all")).toBeOnTheScreen()
  expect(within(card).queryByRole("button", { name: OPEN_IN_TASKS })).toBeNull()
  await fireEvent.press(within(card).getByRole("button", { name: OPEN_CONVERSATION }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: CHILD.id, task: TASK })
  await fireEvent.press(within(card).getByRole("button", { name: stopTaskText(TASK, false) }))
  expect(stopChild).toHaveBeenCalledWith(SESSION, CHILD.id, "subagent")
})

test("a finished shell task offers no stop, no conversation, and no task list the session does not list", async () => {
  await renderAfter([started("task_list", CARD), ended({ Tasks: [{ ...TASK, kind: "shell", task_id: "shell-1", state: "completed" }] })])
  await openRow()
  const card = screen.getByTestId("task-card")
  expect(within(card).getAllByRole("button").map((button) => button.props.accessibilityState?.expanded)).toEqual([false])
})

test("a shell task opens in Tasks at that task, and a failed task shows how it failed", async () => {
  const failed = { ...TASK, kind: "shell", task_id: "shell-1", state: "failed", result_preview: "exit status 2" }
  const open = jest.fn()
  await renderMain(storeWith(reduce(sessionWith(), [started("task_list", CARD), ended({ Tasks: [failed] })]), [LIST_FEATURE]), open)
  await openRow()
  const card = within(screen.getByTestId("task-card"))
  expect(card.getByText(failed.result_preview)).toBeOnTheScreen()
  await fireEvent.press(card.getByRole("button", { name: OPEN_IN_TASKS }))
  expect(open).toHaveBeenCalledWith({ kind: "background", at: { kind: "task", taskId: failed.task_id } })
})

const SAW = { id: RUNNING.id, assignee: "@builder", state: "in_progress", approval: "none", result: null, reason: null, progress: "Running tests", revision: 3, live: { session: WORKER, node: "hub", attempt: 1 } }

test("a commission a tool saw shows who works on it, its state and latest word, and opens Watch while it is live", async () => {
  const store = storeWith(reduce(sessionWith(), [started("commission", CARD), ended({ Peers: { kind: "commission", commission: SAW, receipt: null, notes: [{ seq: 1, kind: "note", body: "Halfway", created_ms: 1 }] } })]))
  const showCommission = jest.fn<AppState["showCommission"]>(() => () => undefined)
  store.setState({ showCommission })
  await renderMain(store)
  await openRow()
  const card = screen.getByTestId("commission-card")
  expect(showCommission).toHaveBeenCalledWith(SAW.id)
  expect(within(card).getByText(SAW.assignee)).toBeOnTheScreen()
  expect(within(card).getByText(STATE_LABELS.in_progress)).toBeOnTheScreen()
  expect(within(card).getByText("Halfway")).toBeOnTheScreen()
  await fireEvent.press(within(card).getByRole("button", { name: WATCH }))
  expect(router.push).toHaveBeenCalledWith(watchHref(SAW.id))
})

test("the hub's copy of a commission stands in for the one the tool saw, and work no machine started offers no Watch", async () => {
  const store = storeWith(reduce(sessionWith(), [started("commission", CARD), ended({ Peers: { kind: "commissions", commissions: [SAW] } })]))
  store.setState({ showCommission: () => () => undefined, commissionViews: { [SAW.id]: { ...RUNNING, state: "completed", result: "Shipped", live: undefined } } })
  await renderMain(store)
  await openRow()
  const card = screen.getByTestId("commission-card")
  expect(within(card).getByText(STATE_LABELS.completed)).toBeOnTheScreen()
  expect(within(card).getByText("Shipped")).toBeOnTheScreen()
  expect(within(card).queryByRole("button", { name: WATCH })).toBeNull()
})

const NOTE_ENTRY = { name: "build.md", tokens: 12, tags: ["build"], origin: { kind: "file", path: "/memory/build.md" }, body: "Run **make check**" }

test.each<[string, object, (store: AppStore) => Promise<void>]>([
  ["lines by id beside their text", { kind: "lines", heading: "Recent", lines: [{ id: 7, count: 1, text: "Prefer bun" }] }, async () => {
    expect(screen.getByText("Recent")).toBeOnTheScreen()
    expect(screen.getByText("7")).toBeOnTheScreen()
    expect(screen.getByText("Prefer bun")).toBeOnTheScreen()
  }],
  ["each note whole a tap away", { kind: "notes", notes: [NOTE_ENTRY] }, async () => {
    expect(screen.queryByText("make check")).toBeNull()
    await fireEvent.press(foldTitled(noteTitle(NOTE_ENTRY)))
    expect(screen.getByText("make check")).toBeOnTheScreen()
  }],
  ["each search hit opening its file", { kind: "hits", query: "bun", hits: [{ seq: 1, name: NOTE_ENTRY.name, heading: "Tools", line: "use bun", path: NOTE_ENTRY.origin.path }] }, async (store) => {
    expect(screen.getByText(memorySearch("bun"))).toBeOnTheScreen()
    expect(screen.getByText("use bun")).toBeOnTheScreen()
    await fireEvent.press(screen.getByRole("link", { name: NOTE_ENTRY.name }))
    expect(openSessionFile).toHaveBeenCalledWith(store, SESSION, NOTE_ENTRY.origin.path, undefined)
  }],
  ["its notes by tag a tap away", { kind: "index", groups: [{ tag: "build", notes: [{ name: NOTE_ENTRY.name, tokens: NOTE_ENTRY.tokens, origin: NOTE_ENTRY.origin }] }] }, async () => {
    await fireEvent.press(foldTitled("build"))
    expect(screen.getByText(noteTitle(NOTE_ENTRY))).toBeOnTheScreen()
  }],
])("memory shows %s", async (_, memory, check) => {
  const store = await renderAfter([started("memory", CARD), ended({ Memory: { notices: ["Saved."], ...memory } })])
  await openRow()
  expect(screen.getByText("Saved.")).toBeOnTheScreen()
  await check(store)
})

const CONVERTED = "notes/contract.md"
const COMPILED = "build/report.pdf"
const CALL_NOTE = "Wrote the file."

test.each<[string, object, string]>([
  ["docs", { Docs: { action: "convert", path: "contract.docx", format: "docx", to: "markdown", written: CONVERTED, text: CALL_NOTE } }, CONVERTED],
  ["typst", { Typst: { action: "compile", path: "report.typ", written: [COMPILED], pages: 1, errors: 0, warnings: 0, text: CALL_NOTE } }, COMPILED],
])("a %s call shows the file it wrote, opening it in the editor, then its note", async (tool, output, written) => {
  const store = await renderAfter([started(tool, CARD), ended(output)])
  await openRow()
  expect(screen.getByText(CALL_NOTE)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("link", { name: written }))
  expect(openSessionFile).toHaveBeenCalledWith(store, SESSION, written, undefined)
})

test("a note the reader opened stays open once its call is closed and opened again", async () => {
  await renderAfter([started("memory", CARD), ended({ Memory: { kind: "notes", notes: [NOTE_ENTRY] } })])
  await openRow()
  await fireEvent.press(foldTitled(noteTitle(NOTE_ENTRY)))
  await fireEvent.press(rowFold())
  await fireEvent.press(rowFold())
  expect(foldTitled(noteTitle(NOTE_ENTRY))).toBeExpanded()
})

test("an environment shows its headline, its facts beside their labels, and each command it looked for", async () => {
  const command = { id: "git", available: true, version: "2.47" }
  await renderAfter([started("execution_environment", CARD), ended({ Environment: { headline: "Linux workstation", summary: "x86_64", facts: [{ label: "Shell", value: "bash" }], commands: [command] } })])
  await openRow()
  expect(screen.getByText("Linux workstation")).toBeOnTheScreen()
  expect(screen.getByText("Shell")).toBeOnTheScreen()
  expect(screen.getByText("bash")).toBeOnTheScreen()
  expect(screen.getByText(commandLine(command))).toBeOnTheScreen()
})

test("instructions show each file by its path, its text a tap away", async () => {
  await renderAfter([started("instructions", CARD), ended({ Instructions: { blocks: [{ path: "AGENTS.md", content: "Use **tabs**" }] } })])
  await openRow()
  expect(screen.queryByText("tabs")).toBeNull()
  await fireEvent.press(foldTitled("AGENTS.md"))
  expect(screen.getByText("tabs")).toBeOnTheScreen()
})

test.each<[string, unknown, string]>([
  ["its text", { text: "plain words" }, "plain words"],
  ["its JSON", { count: 3 }, '"count": 3'],
])("an output of a kind the app does not know shows %s", async (_, value, shown) => {
  await render(<OutputView output={{ Mystery: value } as never} depth={0} />)
  expect(screen.getByText(shown)).toBeOnTheScreen()
})

test.each<[string, unknown, string]>([
  ["null as null", null, "null"],
  ["a string quoted", "hello", '"hello"'],
  ["a number as written", 42, "42"],
])("a JSON value shows %s", async (_, value, shown) => {
  await render(<JsonBlock value={value} />)
  expect(within(screen.getByTestId("json-row")).getByText(shown)).toBeOnTheScreen()
})

test("a large JSON value starts as its root, opens a page of entries, and copies the whole of it formatted", async () => {
  const value = Array.from({ length: 1000 }, (_, index) => index)
  await render(<JsonBlock value={value} />)
  expect(screen.getAllByTestId("json-row")).toHaveLength(1)
  await fireEvent.press(screen.getByRole("button", { expanded: false }))
  expect(screen.getAllByTestId("json-row")).toHaveLength(1 + PAGE_ENTRIES)
  await fireEvent.press(screen.getByRole("button", { name: moreEntries(value.length - PAGE_ENTRIES) }))
  expect(screen.getAllByTestId("json-row")).toHaveLength(1 + 2 * PAGE_ENTRIES)
  await fireEvent.press(screen.getByRole("button", { name: COPY }))
  expect(setStringAsync).toHaveBeenCalledWith(JSON.stringify(value, null, 2))
})

test("JSON nested past any depth opens within the row budget, and a copy of a value no text can hold says so", async () => {
  const deep: unknown[] = []
  let level = deep
  for (let depth = 0; depth < 10_000; depth++) level.push((level = []))
  deep.push(deep)
  const said = jest.spyOn(nativeNotifier, "error").mockImplementation(() => {})
  await render(<JsonBlock value={deep} />)
  await fireEvent.press(screen.getByRole("button", { expanded: false }))
  expect(screen.getAllByTestId("json-row").length).toBeLessThanOrEqual(ROW_BUDGET)
  expect(screen.getByRole("button", { name: MORE_ROWS })).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: COPY }))
  expect(said).toHaveBeenCalledWith(FORMAT_FAILED)
  expect(setStringAsync).not.toHaveBeenCalled()
  said.mockRestore()
})

test("JSON past the row budget offers more rows, and a long string shows whole on request", async () => {
  const long = "x".repeat(SUMMARY_CHARS + 1)
  const value = Object.fromEntries(Array.from({ length: 5 }, (_, outer) => [`k${outer}`, Object.fromEntries(Array.from({ length: PAGE_ENTRIES }, (_, inner) => [`v${inner}`, inner === 0 ? long : inner]))]))
  await render(<JsonBlock value={value} />)
  await fireEvent.press(screen.getAllByRole("button", { expanded: false })[0]!)
  const rows = screen.getAllByTestId("json-row").length
  expect(rows).toBeLessThanOrEqual(ROW_BUDGET)
  await fireEvent.press(screen.getByRole("button", { name: MORE_ROWS }))
  expect(screen.getAllByTestId("json-row").length).toBeGreaterThan(rows)
  await fireEvent.press(screen.getAllByRole("button", { name: showWhole(long.length) })[0]!)
  expect(screen.getByText(JSON.stringify(long))).toBeOnTheScreen()
})

test("a search shows one budget of lines across all its files and the rest a page at a time", async () => {
  const lines = (count: number) => Array.from({ length: count }, (_, index) => ({ line_nr: index + 1, text: `hit ${index}`, is_match: true }))
  const extra = 30
  const grep = { entries: [{ path: FIRST_PATH, groups: [{ lines: lines(GREP_LINES) }] }, { path: EDIT_PATH, groups: [{ lines: lines(extra) }] }] }
  await renderAfter([started("file_grep", CARD, { rawInput: { pattern: "hit" } }), ended({ GrepResult: grep })])
  await openRow()
  expect(screen.getAllByTestId("grep-hit")).toHaveLength(GREP_LINES)
  expect(screen.getAllByTestId("grep-file")).toHaveLength(1)
  await fireEvent.press(screen.getByRole("button", { name: moreEntries(extra) }))
  expect(screen.getAllByTestId("grep-hit")).toHaveLength(GREP_LINES + extra)
  expect(screen.getAllByTestId("grep-file")).toHaveLength(2)
})

test("a call that sent only empty text falls back to its raw output once it ends", async () => {
  await renderAfter([update("tool_call", { title: "Run", status: "completed", content: [{ type: "content", content: { type: "text", text: "" } }], rawOutput: RAW_OUT })])
  await openRow()
  expect(screen.getByText(RAW_OUT)).toBeOnTheScreen()
})

test("an answered option a screen reader reads says what it means, and a long question shows a page at a time", async () => {
  const question = Array.from({ length: 1000 }, (_, line) => `Where now ${line}?`).join("\n")
  const asked = { questions: [{ question, header: QUESTION_HEADER, options: [{ label: PICKED_LABEL, description: "ship it now" }] }] }
  await renderAfter([started("question", CARD, { rawInput: asked }), ended({ Answers: [{ header: QUESTION_HEADER, labels: [PICKED_LABEL] }] })])
  await openRow()
  expect(screen.getByLabelText(`${PICKED}: ${PICKED_LABEL}, ship it now`)).toBeOnTheScreen()
  expect(screen.queryByText(question)).toBeNull()
  expect(within(screen.getByTestId("answered-question")).getByRole("button", { name: /^Show more/ })).toBeOnTheScreen()
})

test("an image too large to send shows its preview once it loads, as the row of one sent whole does", async () => {
  const text = JSON.stringify({ Image: { source: { type: "base64", media_type: "image/png", data: "iVBORw0KGgo=" }, text: "chart" } })
  await loadFull(text, [started("view_image", CARD), ended(deferred(text))])
  expect(await screen.findByTestId("chat-image")).toBeOnTheScreen()
})
