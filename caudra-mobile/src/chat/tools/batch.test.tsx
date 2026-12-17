import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { Dimensions } from "react-native"

import { subagentReport } from "@/acp/meta"
import { structuredEventNotificationSchema, type BatchEntry, type CodeCall, type ToolOutput } from "@/acp/structured"
import { EMPTY_THREAD } from "@/btw/reducer"
import { delegationKey, reduceChildren } from "@/chat/children/session"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { conversationLabel } from "@/chat/children/words"
import { toolKey } from "@/chat/draft"
import { NESTED_BOX_LINES } from "@/chat/output-box"
import { emptySession, reduce } from "@/chat/reducer"
import { STATE_LABELS } from "@/chat/tools/model"
import { MAX_NESTING, moreEntries, PAGE_ENTRIES, TOO_DEEP } from "@/chat/tools/output"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatSession, Subagent, ToolItem } from "@/chat/types"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { BtwSheet } from "~/chat/btw-sheet"
import { ChildSheet } from "~/chat/child-sheet"
import { MessageList } from "~/chat/message-list"
import { TimelineItem } from "~/chat/rows"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { linesHeight } from "~/chat/tools/output-box"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

const BATCH = "batch-1"
const SNIPPET = "code-1"
const CHILD: Subagent = { id: "child-1", label: "Fix the parser", state: "working", tokens: null, activity: null, error: null }
const GRANDCHILD: Subagent = { ...CHILD, id: "grandchild-1", label: "Read the lexer" }
const CHILD_SESSION = `${SESSION}/${CHILD.id}`
const PRINTED = "compiling caudra\n"
const MANY_LINES = Array.from({ length: 10 }, (_, index) => `line ${index}`).join("\n")
const PRINTED_IN_ALL = 100
const EARLIER_LINES = "↑ 94 earlier lines"
const MISSING = "No such file: src/lexer.rs"
const LEGACY_TEXT = "## shell\ncargo build finished"
const IMAGE_TITLE = "The rendered chart"
const IMAGE_DATA = "iVBORw0KGgoAAAANSUhEUg"
const SHELL: BatchEntry = { tool: "shell", effect: "mutating", summary: "cargo build", status: "Running" }
const TASK: BatchEntry = { tool: DELEGATING_TOOL, effect: "orchestrator", summary: GRANDCHILD.label, status: "Running" }
const READ: BatchEntry = { tool: "file_read", effect: "read_only", summary: "src/lexer.rs", status: "Running" }
const HOSTED_SHELL: CodeCall = { server: "caudra", tool: "shell", input: { command: "cargo test" }, status: "running", hosted: { tool: "shell", effect: "mutating" } }
const ROOT: RowScope = { sessionId: SESSION, callSessionId: SESSION, nested: false }

const structured = (event: object): ChatEvent => ({ type: "structured", notification: { sessionId: SESSION, runId: 1, event } as never })
const started = (id: string, toolName: string): ChatEvent => ({
  type: "update",
  update: { sessionUpdate: "tool_call", toolCallId: id, title: toolName, status: "in_progress", _meta: { caudra: { toolName } } },
})
const progress = (index: number, entry: BatchEntry) => structured({ type: "batch_progress", id: BATCH, index, entry })
const printed = (toolCallId: string) => structured({ type: "shellOutput", toolCallId, tail: PRINTED, bytes: PRINTED.length })
const RUNNING: ChatEvent[] = [started(BATCH, "batch"), progress(0, SHELL), progress(1, TASK), progress(2, READ), printed(`${BATCH}:0`)]
const SETTLING: ChatEvent[] = [
  ...RUNNING,
  progress(0, { ...SHELL, status: "Success" }),
  progress(1, { ...TASK, status: "Success" }),
  progress(2, { ...READ, status: "Error", output: { Plain: { text: MISSING } } }),
]
const SETTLED: ChatEvent[] = [...SETTLING, { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: BATCH, status: "completed" } }]

jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)

/** The root after `events`, which run in its own turns, or in the child's conversation where `inChild`. */
function sessionAfter(events: readonly ChatEvent[], inChild = false): ChatSession {
  const shown = inChild ? events.map((event): ChatEvent => ({ type: "child", subagentId: CHILD.id, event })) : events
  const delegations = inChild ? { [delegationKey(SESSION, CHILD_SESSION, `${BATCH}:1`)]: GRANDCHILD.id } : { [`${BATCH}:1`]: GRANDCHILD.id }
  const base = sessionWith([], { subagents: [{ ...CHILD, childSessionId: CHILD_SESSION }, GRANDCHILD], delegations })
  return reduceChildren(reduce(base, shown), shown, null, true)
}

function storeAfter(events: readonly ChatEvent[], inChild = false): AppStore {
  const store = openStore(sessionAfter(events, inChild), [])
  store.setState({ openChild: jest.fn<AppState["openChild"]>() })
  return store
}

async function advance(store: AppStore, events: readonly ChatEvent[], inChild = false) {
  await act(async () => store.setState({ sessions: { [SESSION]: sessionAfter(events, inChild) } }))
}

async function renderChat(store: AppStore) {
  const open = jest.fn()
  await render(
    <StoreContext value={store}>
      <OpenSheet value={open}>
        <RowScopeContext value={ROOT}>
          <MessageList sessionId={SESSION} running />
        </RowScopeContext>
      </OpenSheet>
    </StoreContext>
  )
  return open
}

/** A call the transcript shows settled with `output`. */
function settledCall(id: string, toolName: string, output: ToolOutput): ToolItem {
  return {
    type: "tool", key: toolKey(id), id, early: null,
    call: { title: toolName, toolName, kind: "other", wire: { status: "completed", stage: null }, execution: "succeeded", provenance: "ordinary", content: [], rawInput: {}, rawOutput: undefined, subagentId: null, structured: { output } },
  }
}

async function renderSaved(item: ToolItem) {
  await render(
    <StoreContext value={openStore(sessionWith(), [])}>
      <TranscriptContext value={fixedTranscript({ ...emptySession(SESSION, null), entities: { [item.key]: item } })}>
        <TimelineItem row={{ kind: "tool", id: item.key, key: item.key, turn: "turn-0", size: "tool", footer: null }} />
      </TranscriptContext>
    </StoreContext>
  )
}

/** The fold of the one call row on screen. */
const rowFold = () => within(screen.getByTestId("tool-row")).getAllByTestId("fold")[0]

const failedChild = () => screen.getByLabelText(new RegExp(`${READ.summary}, ${STATE_LABELS.failed}$`))

async function expectRunning(open: jest.Mock | null) {
  expect(rowFold()).toBeExpanded()
  expect(screen.getAllByTestId("tool-row")).toHaveLength(1)
  expect(screen.getAllByTestId("nested-call")).toHaveLength(3)
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(PRINTED.trim())
  const link = screen.queryByRole("button", { name: conversationLabel(GRANDCHILD.label) })
  if (open === null) return expect(link).toBeNull()
  await fireEvent.press(link!)
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: GRANDCHILD.id })
}

function expectSettled() {
  expect(screen.getAllByTestId("tool-row")).toHaveLength(1)
  expect(screen.getAllByTestId("nested-call")).toHaveLength(3)
  expect(screen.queryByTestId("live-tail")).toBeNull()
  expect(failedChild()).toBeOnTheScreen()
  expect(screen.getByText(MISSING)).toBeOnTheScreen()
}

test("a batch in the main chat shows each child, its live tail and its subagent, then how each ended", async () => {
  const store = storeAfter(RUNNING)
  await expectRunning(await renderChat(store))
  await advance(store, SETTLED)
  expectSettled()
})

test("a live batch keeps both conversation links inside its open row when the second child finishes first", async () => {
  const id = "fixture-3-0"
  const labels = ["Find the batched callers", "Map the batched callees"]
  const store = openStore(sessionWith(), [])
  const open = await renderChat(store)
  const receive = async (...events: ChatEvent[]) => act(async () => {
    const session = reduce(store.getState().sessions[SESSION], events)
    store.setState({ sessions: { [SESSION]: reduceChildren(session, events, null, true) } })
  })
  const batchProgress = (index: number, entry: BatchEntry): ChatEvent => ({
    type: "structured", notification: structuredEventNotificationSchema.parse({ sessionId: SESSION, runId: 1, event: { type: "batch_progress", id, index, entry } }),
  })
  const spawned = (description: string, index: number): ChatEvent => ({
    type: "subagent", report: subagentReport({ sessionId: SESSION, description, subagentId: `child-${index}`, parentSessionId: SESSION, childSessionId: `${SESSION}/child-${index}`, parentToolCallId: `${id}:${index}` })!,
  })
  const card = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Batch", family: "batch", verbs: { plain: "Batch", present: "Batching", past: "Batched" }, window: false }
  await receive(structured({ type: "tool_pending", id, name: "batch" }))
  await receive({ type: "update", update: { sessionUpdate: "tool_call", toolCallId: id, title: "Batch", _meta: { caudra: { toolName: "batch", structuredOnly: true, stage: "drafting", card } } } })
  const tasks = labels.map((summary): BatchEntry => ({ tool: "task", effect: "orchestrator", summary, status: "Running", provenance: "early" }))
  await receive(batchProgress(0, tasks[0]), batchProgress(1, tasks[1]))
  await receive({ type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: id, status: "in_progress", title: "3 tools", _meta: { caudra: { toolName: "batch", stage: null, card } } } }, batchProgress(2, SHELL))
  await receive(...labels.map(spawned))
  await receive({ type: "subagent", report: subagentReport({ sessionId: SESSION, subagentId: "child-1", status: "completed" })! }, batchProgress(1, { ...tasks[1], provenance: "adopted", status: "Success" }))

  expect(rowFold()).toBeExpanded()
  const nested = within(screen.getByTestId("nested-calls"))
  for (const [index, label] of labels.entries()) {
    const link = nested.getByRole("button", { name: conversationLabel(label) })
    expect(link).toBeVisible()
    await fireEvent.press(link)
    expect(open).toHaveBeenLastCalledWith({ kind: "child", subagentId: `child-${index}` })
  }
})

test("a failed child the reader closed stays closed as the batch moves on", async () => {
  const store = storeAfter(SETTLING)
  await renderChat(store)
  await fireEvent.press(failedChild())
  expect(screen.queryByText(MISSING)).toBeNull()
  await advance(store, SETTLED)
  expect(failedChild()).toBeOnTheScreen()
  expect(screen.queryByText(MISSING)).toBeNull()
})

test("the activity preview shows batch calls and the steps of the child they started", async () => {
  const session = sessionAfter(RUNNING, true)
  const events: ChatEvent[] = [
    started("outer", DELEGATING_TOOL),
    { type: "child", subagentId: GRANDCHILD.id, event: started("deep", "inspect_grammar") },
  ]
  const base = { ...session, delegations: { ...session.delegations, outer: CHILD.id } }
  const store = openStore(reduceChildren(reduce(base, events), events, null, true), [])
  await renderChat(store)
  const card = within(screen.getByTestId("delegated"))
  expect(card.queryByText(/cargo build/)).toBeNull()
  await fireEvent.press(card.getByText("3 calls"))
  expect(card.getByText(/cargo build/)).toBeOnTheScreen()
  expect(card.getByText(/src\/lexer.rs/)).toBeOnTheScreen()
  expect(card.getByText("Inspect grammar")).toBeOnTheScreen()
  expect(screen.getAllByTestId("tool-row")).toHaveLength(1)
})

test("a batch in a child's conversation opens the subagent that child started", async () => {
  const store = storeAfter(RUNNING, true)
  const open = jest.fn()
  await render(
    <StoreContext value={store}>
      <OpenSheet value={open}>
        <ChildSheet sessionId={SESSION} subagentId={CHILD.id} ready onClose={jest.fn()} />
      </OpenSheet>
    </StoreContext>
  )
  await expectRunning(open)
  await advance(store, SETTLED, true)
  expectSettled()
})

test("a batch in a side answer shows its children, with no way into a subagent the root started under the same id", async () => {
  const store = storeAfter([])
  const answered = (events: readonly ChatEvent[], outcome: "pending" | "answered") => ({
    [SESSION]: { ...EMPTY_THREAD, exchanges: [{ key: "aside-1", question: "What ran?", asideId: "aside-1", answer: reduce(emptySession(SESSION, null), events), outcome }] },
  })
  store.setState({ btwOpen: SESSION, btwThreads: answered(RUNNING, "pending") })
  await render(
    <StoreContext value={store}>
      <RowScopeContext value={ROOT}>
        <BtwSheet sessionId={SESSION} ready />
      </RowScopeContext>
    </StoreContext>
  )
  await expectRunning(null)
  await act(async () => store.setState({ btwThreads: answered(SETTLED, "answered") }))
  expectSettled()
})

test("a shell a batch's snippet runs prints under its own row, never as a row of its own", async () => {
  const snippet: BatchEntry = { tool: "code", effect: "mutating", summary: "Run the tests", status: "Running", output: { Code: { code: "await shell('cargo test')", outcome: { status: "running" }, calls: [HOSTED_SHELL] } } }
  await renderChat(storeAfter([started(BATCH, "batch"), progress(0, snippet), printed(`${BATCH}:0:0`)]))
  expect(screen.getAllByTestId("tool-row")).toHaveLength(1)
  expect(screen.getAllByTestId("nested-call")).toHaveLength(2)
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(PRINTED.trim())
})

test("a snippet's host calls show as they run, each with what it prints", async () => {
  const store = storeAfter([started(SNIPPET, "code"), structured({ type: "code_progress", id: SNIPPET, index: 0, call: HOSTED_SHELL }), printed(`${SNIPPET}:0`)])
  await renderChat(store)
  expect(rowFold()).toBeCollapsed()
  await fireEvent.press(rowFold())
  expect(screen.getAllByTestId("tool-row")).toHaveLength(1)
  expect(screen.getAllByTestId("nested-call")).toHaveLength(1)
  expect(screen.getByTestId("output-box-scroll")).toHaveTextContent(PRINTED.trim())
})

test("a shell a batch runs prints into a box at most six lines tall, which keeps its height and shows how it ended once the batch ends", async () => {
  const many = structured({ type: "shellOutput", toolCallId: `${BATCH}:0`, tail: MANY_LINES, bytes: MANY_LINES.length, lines: PRINTED_IN_ALL })
  const store = storeAfter([...RUNNING, many])
  await renderChat(store)
  expect(screen.getByTestId("output-box-scroll")).toHaveStyle({ height: linesHeight(NESTED_BOX_LINES, Dimensions.get("window").fontScale) })
  expect(screen.getByTestId("output-box-status")).toHaveTextContent(new RegExp(EARLIER_LINES))
  await advance(store, [...RUNNING, many, ...SETTLED.slice(RUNNING.length)])
  expect(screen.getAllByTestId("output-box")).toHaveLength(1)
  expect(screen.getByTestId("output-box-scroll")).toHaveStyle({ height: linesHeight(NESTED_BOX_LINES, Dimensions.get("window").fontScale) })
  expect(screen.getByTestId("output-box-status")).toHaveTextContent(new RegExp(STATE_LABELS.succeeded))
})

test("a batch result saved before batches listed their calls shows its text", async () => {
  await renderSaved(settledCall(BATCH, "batch", { Batch: { entries: [], text: LEGACY_TEXT } }))
  expect(screen.getByText(LEGACY_TEXT)).toBeOnTheScreen()
})

test("an image a batch made shows once, under the batch, and its child only names it", async () => {
  const image: BatchEntry = { ...READ, tool: "view_image", status: "Success", output: { Image: { source: { type: "base64", media_type: "image/png", data: IMAGE_DATA }, text: IMAGE_TITLE } } }
  await renderSaved(settledCall(BATCH, "batch", { Batch: { entries: [image], text: "" } }))
  expect(screen.getAllByTestId("chat-image")).toHaveLength(1)
  expect(screen.getByText(IMAGE_TITLE)).toBeOnTheScreen()
  expect(screen.queryByText(new RegExp(IMAGE_DATA))).toBeNull()
})

test.each([
  [PAGE_ENTRIES, false],
  [PAGE_ENTRIES + 1, true],
])("a batch of %d calls offers more: %p", async (count, offered) => {
  const entries = Array.from({ length: count }, (_, index): BatchEntry => ({ ...READ, status: "Success", summary: `${index}.rs` }))
  await renderSaved(settledCall(BATCH, "batch", { Batch: { entries, text: "" } }))
  expect(screen.getAllByTestId("nested-call")).toHaveLength(PAGE_ENTRIES)
  const more = screen.queryByRole("button", { name: moreEntries(count - PAGE_ENTRIES) })
  expect(more !== null).toBe(offered)
  if (more === null) return
  await fireEvent.press(more)
  expect(screen.getAllByTestId("nested-call")).toHaveLength(count)
})

test.each([
  [MAX_NESTING - 1, false],
  [MAX_NESTING, true],
])("batches nested %d deep say they are too deep: %p", async (levels, tooDeep) => {
  const nested = (level: number): BatchEntry => ({
    tool: "batch", effect: "mutating", summary: `level ${level}`, status: "Success",
    ...(level > 0 && { output: { Batch: { entries: [nested(level - 1)], text: "" } } }),
  })
  await renderSaved(settledCall(BATCH, "batch", { Batch: { entries: [nested(levels)], text: "" } }))
  expect(screen.queryByText(TOO_DEEP) !== null).toBe(tooDeep)
})
