import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { router } from "expo-router"
import { View } from "react-native"

import type { ChangeView } from "@/acp/changes"
import type { ToolOutput } from "@/acp/structured"
import { EMPTY_THREAD } from "@/btw/reducer"
import { LOAD_FULL } from "@/chat/deferred-output"
import { reduceChildren } from "@/chat/children/session"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { conversationLabel } from "@/chat/children/words"
import { emptySession, reduce } from "@/chat/reducer"
import { TODO_STATUS_LABELS, TODO_TOOL } from "@/chat/todos/model"
import { MAX_DIFF_CHARS, NOT_APPLIED, PROPOSED } from "@/chat/tools/edit"
import { moreEntries } from "@/chat/tools/output"
import { SHOW_RAW, STDERR } from "@/chat/tools/shell"
import type { ChatEvent, ChatSession, Subagent } from "@/chat/types"
import { moreLabel } from "@/headless/clipped"
import { SELF_NODE } from "@/lib/node"
import { StoreContext, useApp, type AppState, type AppStore } from "@/store"
import { BtwSheet } from "~/chat/btw-sheet"
import { ChildSheet } from "~/chat/child-sheet"
import { MediaScopeContext } from "~/chat/media"
import { MessageList } from "~/chat/message-list"
import { RowServices } from "~/chat/services"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { EVENT_DETAILS, LOAD_DETAILS } from "~/chat/rows"
import { CARD_BUDGET, FILE_PAGE, OPEN_FULL } from "~/chat/tools/edit"
import { changesHref } from "~/navigation/routes"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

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
const WARNING = "warning: unused import"
const FILTERED = "1 passed"
const PAGED = "paged answer"
const DEFERRED_PAGE = JSON.stringify({ Plain: { text: PAGED } })
const CUT = 10
const HANDLE = "large"
const EVENT_ID = "event-1"
const PREVIEW_LOADED = "Preview loaded."
const SHELL: Extract<ToolOutput, { Shell: unknown }>["Shell"] = {
  model_text: FILTERED, relative_workdir: ".", timeout_ms: 1000, duration_ms: 10, exit_code: 0, signal: null, timed_out: false, output_limit_exceeded: false,
  final_sequence: 1, stdout_utf8_bytes: RAW_OUT.length, stderr_utf8_bytes: WARNING.length, stdout: RAW_OUT, stderr: WARNING,
  stdout_capture_truncated: false, stderr_capture_truncated: false, stdout_preview_truncated: false, stderr_preview_truncated: false,
  stdout_redraws_collapsed: 0, stderr_redraws_collapsed: 0, filter: { stages: ["dedupe"], unfiltered_utf8_bytes: 100, filtered_utf8_bytes: 10 },
}

jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))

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

function storeWith(session: ChatSession): AppStore {
  const store = openStore(session, [])
  store.setState({ openChild: jest.fn<AppState["openChild"]>(), editDiff: jest.fn<AppState["editDiff"]>(async () => null) })
  return store
}

async function renderMain(store: AppStore) {
  await render(
    <StoreContext value={store}>
      <MediaScopeContext value={{ session: SESSION, node: SELF_NODE }}>
        <OpenSheet value={jest.fn()}>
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

test("a running shell opens on its own to what it prints, and stays open once it ends", async () => {
  const running = [started("shell", { ...CARD, window: true }, { rawInput: { command: "cargo build" } }), printed(PRINTED)]
  const store = await renderAfter(running)
  expect(rowFold()).toBeExpanded()
  expect(screen.getByText(PRINTED)).toBeOnTheScreen()
  await advance(store, [...running, ended({ Shell: { ...SHELL, filter: null } })])
  expect(rowFold()).toBeExpanded()
  expect(screen.getByText(RAW_OUT)).toBeOnTheScreen()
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
