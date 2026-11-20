import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"

import { subagentReport } from "@/acp/meta"
import { delegationKey, reduceChildren } from "@/chat/children/session"
import { childUsage } from "@/chat/children/facts"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { conversationLabel } from "@/chat/children/words"
import { formatElapsed } from "@/chat/clock"
import { EMPTY_TRANSCRIPT, reduce } from "@/chat/reducer"
import type { TimelineRow } from "@/chat/timeline"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { ChatEvent, ChatItem, ChatSession, Subagent, ToolItem } from "@/chat/types"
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
const SPAWNED: ChatItem = { type: "subagent", key: "subagent:child-1", subagent: CHILD }
const GRANDCHILD: Subagent = { ...CHILD, id: "grandchild-1", label: "Read the lexer" }
const CHILD_SESSION = `${SESSION}/${CHILD.id}`
const ROOT: RowScope = { sessionId: SESSION, callSessionId: SESSION, nested: false }
const IN_CHILD: RowScope = { sessionId: SESSION, callSessionId: CHILD_SESSION, nested: true }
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

function row(kind: TimelineRow["kind"], id: string): TimelineRow {
  return { kind, id, key: id, turn: "turn-0", size: kind, footer: null } as TimelineRow
}

async function renderRow(shown: TimelineRow, scope: RowScope = ROOT, child: Subagent = CHILD) {
  const delegations = { [CALL]: CHILD.id, [delegationKey(SESSION, CHILD_SESSION, CALL)]: GRANDCHILD.id }
  const store = openStore(sessionWith([PROMPT], { subagents: [child, GRANDCHILD], delegations }), [])
  const entities = { [PROMPT.key]: PROMPT, [REPLY.key]: REPLY, [DELEGATION.key]: DELEGATION, [SPAWNED.key]: SPAWNED }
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

test("a delegating call says what its child used and how long it ran", async () => {
  const done: Subagent = { ...CHILD, state: "completed", tokens: 12_400, durationMs: 42_000 }
  await renderRow(row("tool", DELEGATION.key), ROOT, done)
  expect(screen.getByText(childUsage(done, undefined)[0]!)).toBeOnTheScreen()
  expect(screen.getByText(formatElapsed(done.durationMs!))).toBeOnTheScreen()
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

async function renderLive(session: ChatSession) {
  const open = jest.fn()
  await render(
    <StoreContext value={openStore(session, [])}>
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

test("a child's status line opens its conversation", async () => {
  const open = await renderRow(row("subagent", SPAWNED.key))
  await fireEvent.press(screen.getByTestId("subagent-row"))
  expect(open).toHaveBeenCalledWith({ kind: "child", subagentId: CHILD.id })
})
