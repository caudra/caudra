import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"

import { subagentReport } from "@/acp/meta"
import { compileReview } from "@/chat/review"
import { PROVENANCE_LABELS, STATE_LABELS } from "@/chat/tools/model"
import { delegationKey, reduceChildren } from "@/chat/children/session"
import { childUsage } from "@/chat/children/facts"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { BRIEF, CHILD_DETAILS, CHILD_STATES, conversationLabel, earlierSteps, OUTPUT_SCHEMA, PHASE_WORDS } from "@/chat/children/words"
import { formatElapsed } from "@/chat/clock"
import { toolKey } from "@/chat/draft"
import { NOTICES_NOUN } from "@/chat/observation"
import { EMPTY_TRANSCRIPT, reduce } from "@/chat/reducer"
import { OPEN_OUTPUT } from "@/chat/shell-view"
import type { TimelineRow } from "@/chat/timeline"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatItem, ChatSession, Subagent, ToolItem } from "@/chat/types"
import { GUIDE_FEATURE, GUIDE_FIELD } from "@/orchestration/model"
import { StoreContext } from "@/store"
import { TimelineItem } from "~/chat/rows"
import { OpenSheet, RowScopeContext, type RowScope } from "~/chat/sheets"
import { nativeNotifier } from "~/servers/notifier"
import { openStore, promptItem, SESSION, sessionWith } from "~/test/chat-session"

const CALL = "call-1"
const CHILD: Subagent = { id: "child-1", label: "Fix the parser", state: "working", tokens: null, activity: null, error: null }
const PROMPT = promptItem("msg_01h455vb4pex5vsknk084sn02q", "Find the failing test")
const REPLY: ChatItem = { type: "message", key: "reply-1", role: "agent", text: "The **fix**:\n\n```ts\nconst ok = true" }
const DELEGATION: ToolItem = {
  type: "tool", key: `tool:${CALL}`, id: CALL, early: null,
  call: { title: DELEGATING_TOOL, toolName: DELEGATING_TOOL, kind: "other", wire: { status: "in_progress", stage: null }, execution: "running", provenance: "ordinary", content: [], rawInput: {}, rawOutput: undefined, subagentId: null },
}
const GRANDCHILD: Subagent = { ...CHILD, id: "grandchild-1", label: "Read the lexer" }
const CHILD_SESSION = `${SESSION}/${CHILD.id}`
const ROOT: RowScope = { sessionId: SESSION, callSessionId: SESSION, nested: false }
const IN_CHILD: RowScope = { sessionId: SESSION, callSessionId: CHILD_SESSION, nested: true }
const CHILD_DOING = "Reading the lexer"
const CHILD_FAILURE = "The lexer crashed."
const LIVE_CALL = "fixture-4-0"
const LIVE_CHILD = "tsk_find-the-callers"
const LIVE_DELEGATION: ChatEvent = {
  type: "update",
  update: { sessionUpdate: "tool_call", toolCallId: LIVE_CALL, title: CHILD.label, kind: "other", status: "in_progress", _meta: { caudra: { toolName: DELEGATING_TOOL } } },
}
/** `_caudra/subagent/spawned` as the server sends it to a client that asked for child sessions. */
const LIVE_SPAWNED = {
  sessionId: SESSION,
  subagentId: LIVE_CHILD,
  parentPromptId: null,
  description: CHILD.label,
  model: "scripted",
  childSessionId: `${SESSION}/${LIVE_CHILD}`,
  parentToolCallId: LIVE_CALL,
  parentSessionId: SESSION,
  startedAt: 1_700_000_000,
  prompt: "Find the callers for the check.",
  thinking: null,
}

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
afterEach(() => { jest.restoreAllMocks() })

jest.mock("~/servers/provider", () => ({ useServers: () => ({ active: null }) }))

function row(kind: TimelineRow["kind"], id: string): TimelineRow {
  return { kind, id, key: id, turn: "turn-0", size: kind, footer: null } as TimelineRow
}

async function renderRow(shown: TimelineRow, scope: RowScope = ROOT, item?: ChatItem, child: Subagent = CHILD) {
  const delegations = { [CALL]: CHILD.id, [delegationKey(SESSION, CHILD_SESSION, CALL)]: GRANDCHILD.id }
  const store = openStore(sessionWith([PROMPT], { subagents: [child, GRANDCHILD], delegations }), [])
  const entities = { [PROMPT.key]: PROMPT, [REPLY.key]: REPLY, [DELEGATION.key]: DELEGATION, ...(item && { [item.key]: item }) }
  const open = jest.fn()
  await render(
    <StoreContext value={store}>
      <TranscriptContext value={fixedTranscript({ ...EMPTY_TRANSCRIPT, entities })}>
        <RowScopeContext value={scope}>
          <OpenSheet value={open}>
            <TimelineItem row={shown} />
          </OpenSheet>
        </RowScopeContext>
      </TranscriptContext>
    </StoreContext>
  )
  return open
}

test.each([[ROOT, "Caudra"], [IN_CHILD, "Subagent"]] as const)("a reply names the speaker and the model that wrote it in %j", async (scope, name) => {
  const model = "provider/previous-model"
  await renderRow(row("reply", REPLY.key), scope, { ...REPLY, model })
  expect(screen.getByRole("header", { name })).toBeOnTheScreen()
  expect(screen.getByTestId("agent-message")).toHaveTextContent(model, { exact: false })
})

test("a visual offers the stored SVG through the document viewer, not a raster thumbnail", async () => {
  const media = { sha256: "a".repeat(64), bytes: 100 }
  const title = "Header layout"
  await renderRow({
    kind: "visual", id: "tool:1", key: "visual:tool:1", size: "visual:svg", footer: null, turn: "turn-0",
    media: { kind: "svg", title, source: { type: "media", ...media }, render: { title, media, bytes: media.bytes, display: "inline", view_box: [0, 0, 200, 80] } }
  })
  expect(screen.getByText(title)).toBeDefined()
  expect(screen.getByTestId("media-label")).toBeDefined()
  expect(screen.queryByTestId("chat-image")).toBeNull()
})

test("a prompt shows compiled notes between the surrounding paragraphs", async () => {
  const review = compileReview([{ label: "tool result", quote: "Result", comment: "Check the count" }])
  await renderRow(row("prompt", PROMPT.key), ROOT, { ...PROMPT, text: `Before\n${review}\nAfter` })
  for (const text of ["Before", "Review · 1 note", "Tool result", "Result", "Check the count", "After"]) expect(screen.getByText(text)).toBeDefined()
})

test.each(["observation", "stopped", "autopilot", "warning", "success", "error", "info"] as const)("notice kind %s selects its glyph", async kind => {
  const item = { type: "notice" as const, key: "n", text: "Notice", ...(kind === "stopped" ? { ended: kind } : kind === "observation" ? { observation: true } : { tone: kind }) }
  await renderRow(row("notice", item.key), ROOT, item)
  expect(screen.getByTestId(`notice-icon-${kind}`, { includeHiddenElements: true })).toBeDefined()
})

test("a quiet stack shows only its count and opens to independently expandable notices", async () => {
  const titles = ["Environment", "Model favorites", "MCP servers", "Build Mode"]
  const notices: ChatItem[] = titles.map((title, index) => ({
    type: "notice", key: `stack-${index}`, tone: "info", observation: true,
    text: index === 0 ? title : `<system-reminder>\n# ${title}\n\nDetails ${index}\n</system-reminder>`,
  }))
  await render(
    <StoreContext value={openStore(sessionWith([PROMPT]), [])}>
      <TranscriptContext value={fixedTranscript({ ...EMPTY_TRANSCRIPT, entities: Object.fromEntries(notices.map((item) => [item.key, item])) })}>
        <TimelineItem row={{ kind: "notice-group", key: "notices:stack-0", turn: "turn-0", size: "notice-group", footer: null, ids: notices.map((item) => item.key) }} />
      </TranscriptContext>
    </StoreContext>
  )
  const stack = within(screen.getByTestId("notice-group"))
  const count = `${titles.length} ${NOTICES_NOUN}`
  expect(stack.getByTestId("notice-stack-layers")).toBeVisible()
  expect(stack.queryByText(/Environment|Details/)).toBeNull()
  await fireEvent.press(stack.getByRole("button", { name: count, expanded: false }))
  expect(stack.queryByTestId("notice-stack-layers")).toBeNull()
  expect(stack.getAllByTestId("notice").map((notice) => notice.props.children)).toEqual(titles)
  expect(stack.queryByRole("button", { name: titles[0] })).toBeNull()
  expect(stack.queryByText(/Details/)).toBeNull()

  await fireEvent.press(stack.getByRole("button", { name: titles[1], expanded: false }))
  expect(stack.getByText("Details 1")).toHaveProp("selectable", true)
  expect(stack.queryByText("Details 2")).toBeNull()
  await fireEvent.press(stack.getByRole("button", { name: titles[2] }))
  await fireEvent.press(stack.getByRole("button", { name: titles[1], expanded: true }))
  expect(stack.queryByText("Details 1")).toBeNull()
  expect(stack.getByText("Details 2")).toBeVisible()
  await fireEvent.press(stack.getByRole("button", { name: count, expanded: true }))
  expect(stack.queryByText(/Environment|Details/)).toBeNull()
})

test("a collapsed tool header shows its live annotation and early provenance", async () => {
  const item: ToolItem = { ...DELEGATION, call: { ...DELEGATION.call, toolName: "file_index", provenance: "early", structured: { annotation: "Reading symbols" } } }
  await renderRow(row("tool", item.key), ROOT, item)
  expect(screen.getByText(PROVENANCE_LABELS.early)).toBeDefined()
  expect(screen.getByText("Reading symbols")).toBeDefined()
})

test("a turn ending in error needs no notice tone to show its error icon", async () => {
  await renderRow(row("notice", "end"), ROOT, { type: "notice", key: "end", text: "Error", ended: "error" })
  expect(screen.getByTestId("notice-icon-error", { includeHiddenElements: true })).toBeDefined()
})

test.each([["Copy", REPLY.text], ["Copy as Markdown", `${REPLY.text}\n\`\`\``]])("a reply's %s copies the full row and closes the sheet", async (label, expected) => {
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  await renderRow(row("reply", REPLY.key))
  await fireEvent(screen.getByText("The fix:"), "longPress")
  await fireEvent.press(screen.getByRole("button", { name: label }))
  expect(setStringAsync).toHaveBeenLastCalledWith(expected)
  expect(notice).toHaveBeenCalledWith("Copied")
  expect(screen.queryByTestId("reply-sheet")).toBeNull()
})

test("a delegating call opens the conversation of the child it started", async () => {
  const open = await renderRow(row("tool", DELEGATION.key))
  await fireEvent.press(screen.getByRole("button", { name: conversationLabel(CHILD.label) }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: CHILD.id })
})

test("a delegating call's card says how its child stands, and what it used and how long it ran under Details", async () => {
  const done: Subagent = { ...CHILD, state: "completed", tokens: 12_400, durationMs: 42_000 }
  await renderRow(row("tool", DELEGATION.key), ROOT, undefined, done)
  const card = within(screen.getByTestId("delegated"))
  expect(card.getByTestId("child-standing")).toHaveTextContent(CHILD_STATES.completed)
  expect(card.queryByText(formatElapsed(done.durationMs!))).toBeNull()
  await fireEvent.press(card.getByRole("tab", { name: CHILD_DETAILS }))
  expect(card.getByText(childUsage(done, undefined)[0]!)).toBeOnTheScreen()
  expect(card.getByText(formatElapsed(done.durationMs!))).toBeOnTheScreen()
})

test.each<[string, Subagent, string, string]>([
  ["what its running child does", { ...CHILD, activity: CHILD_DOING }, "child-doing", CHILD_DOING],
  ["how its child failed", { ...CHILD, state: "failed", error: CHILD_FAILURE }, "child-failure", CHILD_FAILURE],
])("a delegating call's card shows %s without opening Details", async (_shows, child, testID, text) => {
  await renderRow(row("tool", DELEGATION.key), ROOT, undefined, child)
  expect(screen.getByTestId(testID)).toHaveTextContent(text)
})

test("a delegating call in a child's conversation opens the child that call started, never the root's", async () => {
  const open = await renderRow(row("tool", DELEGATION.key), IN_CHILD)
  await fireEvent.press(screen.getByRole("button", { name: conversationLabel(GRANDCHILD.label) }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: GRANDCHILD.id })
})

/** The root's session after `events`, as the chat machine applies them. */
function liveSession(events: readonly ChatEvent[]): ChatSession {
  const base = sessionWith([PROMPT])
  return reduceChildren(reduce(base, events, null), events, null, true)
}

async function renderLive(session: ChatSession, store = openStore(session, [])) {
  const open = jest.fn()
  await render(
    <StoreContext value={store}>
      <TranscriptContext value={fixedTranscript(session)}>
        <RowScopeContext value={ROOT}>
          <OpenSheet value={open}>
            <TimelineItem row={row("tool", `tool:${LIVE_CALL}`)} />
          </OpenSheet>
        </RowScopeContext>
      </TranscriptContext>
    </StoreContext>
  )
  return open
}

async function runningCard(events: ChatEvent[] = []) {
  const session = liveSession([LIVE_DELEGATION, { type: "subagent", report: subagentReport({ ...LIVE_SPAWNED, prompt: "**Find callers**" })! }, ...events])
  const store = openStore(session, [GUIDE_FEATURE])
  const load = jest.fn()
  store.setState({ openChild: load })
  const open = await renderLive(session, store)
  const finish = async () => {
    const subagents = session.subagents.map(child => ({ ...child, state: "completed" as const, output: "**Caller found**" }))
    await act(async () => store.setState({ sessions: { [SESSION]: { ...session, subagents } } }))
  }
  return { load, open, finish }
}

test("a batch in subagent Activity takes one row until expanded", async () => {
  const id = "batch-1"
  const summary = "src/lexer.rs"
  const child = (event: ChatEvent): ChatEvent => ({ type: "child", subagentId: LIVE_CHILD, event })
  await runningCard([
    child({ type: "update", update: { sessionUpdate: "tool_call", toolCallId: id, title: "batch", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } }),
    child({ type: "structured", notification: { sessionId: `${SESSION}/${LIVE_CHILD}`, runId: 1, event: { type: "batch_progress", id, index: 0, entry: { tool: "file_read", effect: "read_only", summary, status: "Error" } } } as never }),
  ])
  expect(screen.queryByText(new RegExp(summary))).toBeNull()
  await fireEvent.press(screen.getByText("1 failed"))
  expect(screen.getByText(new RegExp(summary))).toBeOnTheScreen()
  await fireEvent.press(screen.getByText("1 call"))
  expect(screen.queryByText(new RegExp(summary))).toBeNull()
})

test("the last ten steps give way to a rendered result without losing history", async () => {
  const events = Array.from({ length: 11 }, (_, i): ChatEvent => ({
    type: "child", subagentId: LIVE_CHILD, event: { type: "update", update: { sessionUpdate: "tool_call", toolCallId: `read-${i}`, title: `path-${i}.rs`, status: "completed", _meta: { caudra: { toolName: "file_read" } } } },
  }))
  events.push({ type: "child", subagentId: LIVE_CHILD, event: { type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Progress" } } } })
  const { finish } = await runningCard(events)
  expect(screen.getByText(earlierSteps(2))).toBeOnTheScreen()
  expect(screen.getAllByText(/path-\d+\.rs/)).toHaveLength(9)
  expect(screen.queryByText(/path-1\.rs/)).toBeNull()
  await fireEvent.press(screen.getByText(BRIEF))
  await fireEvent.press(screen.getByText("Activity"))
  await finish()
  expect(screen.getByText("Caller found")).toBeOnTheScreen()
  expect(screen.queryByText(earlierSteps(2))).toBeNull()
  await fireEvent.press(screen.getByText("Activity"))
  expect(screen.getByText(PHASE_WORDS.reply.done)).toBeOnTheScreen()
  expect(screen.getByText(earlierSteps(2))).toBeOnTheScreen()
})

test.each([BRIEF, CHILD_DETAILS])("finishing keeps the selected %s without fetching the child", async name => {
  const { load, open, finish } = await runningCard()
  await fireEvent.press(screen.getByRole("tab", { name }))
  expect(load).not.toHaveBeenCalled()
  expect(open).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: GUIDE_FIELD }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: LIVE_CHILD, focusGuide: true })
  await finish()
  expect(screen.getByRole("tab", { name, selected: true })).toBeOnTheScreen()
  expect(screen.getByText(name === BRIEF ? "Find callers" : LIVE_SPAWNED.model)).toBeOnTheScreen()
  expect(screen.queryByText("Guide")).toBeNull()
  await fireEvent.press(screen.getByText("Results"))
  expect(screen.getByText("Caller found")).toBeOnTheScreen()
  await fireEvent.press(screen.getByText("Full transcript"))
  expect(open).toHaveBeenLastCalledWith({ kind: "child", subagentId: LIVE_CHILD })
  expect(load).not.toHaveBeenCalled()
})

test("Details shows the requested output schema", async () => {
  const rawInput = { output_schema: { properties: { callers: { type: "array" } } } }
  await renderRow(row("tool", DELEGATION.key), ROOT, { ...DELEGATION, call: { ...DELEGATION.call, rawInput } })
  await fireEvent.press(screen.getByText(CHILD_DETAILS))
  expect(screen.getByText(OUTPUT_SCHEMA)).toBeOnTheScreen()
  expect(screen.getByText(/callers\[\]/)).toBeOnTheScreen()
})

test("a delegating call links its child once the server announces it with a session of its own", async () => {
  const open = await renderLive(liveSession([LIVE_DELEGATION, { type: "subagent", report: subagentReport(LIVE_SPAWNED)! }]))
  await fireEvent.press(screen.getByRole("button", { name: conversationLabel(CHILD.label) }))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: LIVE_CHILD })
})

test("a session a client without child work opened announces no child, so its delegating call links none", async () => {
  await renderLive(liveSession([LIVE_DELEGATION]))
  expect(screen.getByTestId("tool-row")).toBeOnTheScreen()
  expect(screen.queryByTestId("open-child")).toBeNull()
})

test.each<[string, RowScope, string | null]>([
  ["the session's own", ROOT, null],
  ["a child's", { ...IN_CHILD, lane: CHILD.id }, CHILD.id],
])("a running command in %s rows opens its output beside its line", async (_rows, scope, lane) => {
  const shell: ToolItem = { ...DELEGATION, key: toolKey("call-shell"), id: "call-shell", call: { ...DELEGATION.call, title: "make", toolName: "shell", kind: "execute", rawInput: { command: "make" } } }
  const open = await renderRow(row("tool", shell.key), scope, shell)
  const badge = within(screen.getByTestId("activity-icon")).getByTestId("activity-badge")
  expect(within(badge).getByLabelText(STATE_LABELS.running)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: OPEN_OUTPUT }))
  expect(open).toHaveBeenCalledWith({ kind: "shell", shell: { callId: shell.id, lane } })
})

test("a call that runs no command offers no output to open", async () => {
  await renderRow(row("tool", DELEGATION.key))
  expect(screen.queryByRole("button", { name: OPEN_OUTPUT })).toBeNull()
})
