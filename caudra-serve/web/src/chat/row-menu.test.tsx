import { afterEach, expect, mock, test } from "bun:test"
import { act, type MouseEvent as ReactMouseEvent } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toastsFromNow } from "#web/test/toasts"

import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { REVERT_AT_FEATURE, REVERT_FEATURE, REVERT_PENDING, SESSION_REVERT, SESSION_UNREVERT, UNREVERT_FEATURE, pendingRevertOf, restoreText, revertPendingSchema, type RevertAnchor } from "@/acp/controls"
import { ChatRowMenu } from "#web/chat/row-menu"
import { NESTED_NOTE, rowAnchor } from "@/chat/row-actions"
import { OPEN_OUTPUT, STOP_COMMAND } from "@/chat/shell-view"
import { BACKGROUND_CHILD } from "@/chat/children/words"
import { SHELL_CONTROL_FEATURE, SHELL_STOP } from "@/acp/shell"
import { CITE_LABEL, QUOTE_ELSEWHERE } from "@/chat/cite-words"
import { fixedTranscript, ServicesContext, TranscriptContext } from "@/chat/transcript"
import { emptySession, reduce } from "@/chat/reducer"
import { chatStory, given, selfReady, SELF } from "@/chat/machine/fixtures"
import { update } from "@/chat/machine/update"
import type { MessageItem, ToolItem } from "@/chat/types"
import { FORK_METHOD } from "@/sessions/rename"
import { forkBeforeSchema } from "@/sessions/meta"
import { invoker } from "#web/hooks/use-focus-return"
import ControlsPanel from "#web/controls/panel"
import { renderToStaticMarkup } from "react-dom/server"
import { couldNotCopy } from "#web/lib/clipboard"
import { controlsOf, StoreContext, type AppStore } from "@/store"
import { listing, opened, SESSION, until } from "#web/test/owner-agent"

const MESSAGE = "msg_01h455vb4pex5vsknk084sn02q"
const CALL = "call-1"
const TEXT = "**Keep this markdown.**"
const CHILD = "fork-child"
const FEATURES = [REVERT_AT_FEATURE, REVERT_FEATURE, FORK_FEATURE, REWIND_FEATURE, RETRY_FEATURE, UNREVERT_FEATURE]
const PANEL = '[data-testid="row-details-panel"]'
const PROMPT: MessageItem = { type: "message", key: `user:${MESSAGE}`, role: "user", text: TEXT }
const REPLY: MessageItem = { ...PROMPT, key: `agent:${MESSAGE}`, role: "agent" }
const THOUGHT: MessageItem = { ...PROMPT, key: `thought:${MESSAGE}:thought:2`, role: "thought" }
const TOOL: ToolItem = {
  type: "tool", key: `tool:${CALL}`, id: CALL, early: null,
  call: { title: "shell", toolName: "shell", kind: "execute", wire: { status: "completed", stage: null }, execution: "succeeded", provenance: "ordinary", content: [], rawInput: { command: "pwd" }, rawOutput: "/project", subagentId: null },
}
const ANCHORS: [MessageItem | ToolItem, RevertAnchor][] = [
  [PROMPT, { messageId: MESSAGE, role: "user" }],
  [REPLY, { messageId: MESSAGE, role: "agent" }],
  [THOUGHT, { messageId: MESSAGE, role: "thought", part: 2 }],
  [TOOL, { toolCallId: CALL }],
]
let root: Root | null = null
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

test.each(ANCHORS)("anchors %o using saved ids", (item, anchor) => {
  expect(rowAnchor(item)).toEqual(anchor)
  const params = { sessionId: SESSION, cwd: "/project", mcpServers: [] }
  expect(forkBeforeSchema.safeParse({ ...params, at: anchor }).success).toBe(true)
  expect(forkBeforeSchema.safeParse({ ...params, at: anchor, messageId: MESSAGE }).success).toBe(false)
})

test.each(ANCHORS)("the revert dialog confirms the selected row %o", async (item, anchor) => {
  const [store, agent] = await opened(listing(FEATURES))
  agent.answers[SESSION_REVERT] = { status: "preview" }
  agent.answers[SESSION_UNREVERT] = { status: "applied" }
  await mount(store, item)
  const trigger = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === "Revert…")!
  await act(async () => trigger.click())
  const dialog = document.querySelector('[role="dialog"]')!
  expect(dialog !== null).toBe(true)
  const mode = dialog.querySelector("select")!
  await act(async () => { mode.value = "files"; mode.dispatchEvent(new Event("change", { bubbles: true })) })
  const confirm = [...dialog.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent === "Revert")!
  await act(async () => confirm.click())
  expect(agent.requests(SESSION_REVERT)).toEqual([{ sessionId: SESSION, at: anchor, mode: "files" }])
  expect(dialog.textContent).toContain(restoreText("preview"))
  agent.answers[SESSION_REVERT] = { status: "applied" }
  const shown = toastsFromNow()
  await act(async () => confirm.click())
  const notice = shown().find((entry) => "title" in entry && entry.title === restoreText("applied"))!
  const action = "action" in notice ? notice.action : null
  if (!action || typeof action !== "object" || !("onClick" in action)) throw new Error("Revert toast has no Undo action")
  expect(action.label).toBe("Undo")
  await act(async () => action.onClick(new MouseEvent("click") as unknown as ReactMouseEvent<HTMLButtonElement>))
  expect(agent.requests(SESSION_UNREVERT)).toEqual([{ sessionId: SESSION }])
})

test("pending revert notifications from an old socket cannot change controls", () => {
  const start = given()
  const model = chatStory(start, ...selfReady())
  const channel = model.links[SELF].channel!
  const message = { type: "RevertPending", key: SELF, sessionId: SESSION, pending: true } as const
  expect(update(model, { ...message, channel }, start.world).effects).toEqual([{ type: "SetRevertPending", sessionId: SESSION, pending: true }])
  expect(update(model, { ...message, channel: channel + 1 }, start.world).effects).toEqual([])
  expect(update(model, { ...message, channel, pending: false }, start.world).effects).toEqual([])
})

test("Controls hides Undo until a revert is pending when revertAt is present", async () => {
  const [store] = await opened(listing(FEATURES))
  const panel = () => {
    store.getInitialState = store.getState
    return renderToStaticMarkup(<StoreContext value={store}><ControlsPanel sessionId={SESSION} close={() => undefined} /></StoreContext>)
  }
  expect(panel()).not.toContain("Undo the last revert")
  store.getState().patchControls(SESSION, { pendingRevert: true })
  expect(panel()).toContain("Undo the last revert")
})

test.each(["prompt:local", `thought:${MESSAGE}`, `thought:${MESSAGE}#-1`, `agent:${MESSAGE}#0`])("does not anchor %s", (key) => {
  expect(rowAnchor({ ...PROMPT, key })).toBeNull()
})

test("unsaved prompts and unresolved calls have no anchor", () => {
  expect(rowAnchor({ ...PROMPT, local: "pending" })).toBeNull()
  expect(rowAnchor({ ...TOOL, call: { ...TOOL.call, execution: "running" } })).toBeNull()
  expect(rowAnchor({ ...TOOL, call: { ...TOOL.call, execution: "unknown" } })).toBeNull()
})

test.each(["end_turn", "cancelled"])("a local prompt answered with %s offers its actions without a sender echo", async (stopReason) => {
  const [store] = await opened(listing(FEATURES))
  const sent = reduce(store.getState().sessions[SESSION], [{ type: "prompt-sent", promptId: MESSAGE, messageId: MESSAGE, text: TEXT }])
  expect(rowAnchor(sent.entities[PROMPT.key] as MessageItem)).toBeNull()
  const answered = reduce(sent, [
    { type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: `${MESSAGE}-reply`, content: { type: "text", text: "Answer" } } },
    { type: "turn-ended", promptId: MESSAGE, stopReason, error: null },
  ])
  store.setState({ sessions: { ...store.getState().sessions, [SESSION]: answered } })
  await mount(store, answered.entities[PROMPT.key] as MessageItem)
  expect(menuItems()).toEqual(["Copy", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE, "Edit", "Retry", "Fork before this prompt", "Revert…"])
})

test.each<[MessageItem | ToolItem, string[]]>([
  [PROMPT, ["Copy", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE, "Edit", "Retry", "Fork before this prompt", "Revert…"]],
  [REPLY, ["Copy response", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE, "Fork here", "Revert…"]],
  [THOUGHT, ["Copy", "Review passages", "Fork here", "Revert…"]],
  [TOOL, [OPEN_OUTPUT, "Copy command", "Copy output", "Review passages", "Fork here", "Revert…"]],
])("renders supported actions on %o", async (item, actions) => {
  const [store] = await opened(listing(FEATURES))
  await mount(store, item)
  expect(menuItems()).toEqual(actions)
})

test.each([PROMPT, REPLY, THOUGHT, TOOL])("without revertAt, only prompts retain the old fork on %o", async (item) => {
  const [store] = await opened(listing([FORK_FEATURE]))
  await mount(store, item)
  expect(menuItems()).toEqual(item === PROMPT ? ["Copy", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE, "Fork before this prompt"] : item === REPLY ? ["Copy response", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE] : item === THOUGHT ? ["Copy", "Review passages"] : [OPEN_OUTPUT, "Copy command", "Copy output", "Review passages"])
})

test.each([PROMPT, REPLY, THOUGHT, TOOL])("nested %o offers copy and review", async (item) => {
  const [store] = await opened(listing(FEATURES))
  await mount(store, item, { nested: true })
  expect(menuItems()).toEqual(item.type === "message" ? [item === REPLY ? "Copy response" : "Copy", "Review passages"] : [OPEN_OUTPUT, "Copy command", "Copy output", "Review passages"])
})

test.each([PROMPT, REPLY, THOUGHT, TOOL])("a running session allows only prompt forks on %o", async (item) => {
  const [store] = await opened(listing(FEATURES))
  store.setState({ sessions: { ...store.getState().sessions, [SESSION]: { ...store.getState().sessions[SESSION], turn: { promptId: "running" } } } })
  await mount(store, item)
  expect(menuItems()).toEqual(item === PROMPT ? ["Copy", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE, "Fork before this prompt"] : item === REPLY ? ["Copy response", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE] : item === THOUGHT ? ["Copy", "Review passages"] : [OPEN_OUTPUT, "Copy command", "Copy output", "Review passages"])
})

test.each([FORK_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE])("revertAt does not imply %s", async (withheld) => {
  const [store] = await opened(listing(FEATURES.filter((feature) => feature !== withheld)))
  store.getState().patchControls(SESSION, { pendingRevert: true })
  await mount(store, REPLY)
  const items = menuItems()
  expect(items.includes("Fork here")).toBe(withheld !== FORK_FEATURE)
  expect(items.includes("Revert…")).toBe(withheld !== REVERT_FEATURE)
  expect(items.includes("Undo the last revert")).toBe(withheld !== UNREVERT_FEATURE)
})

test("earlier prompts omit Retry and their accessible names retain an excerpt", async () => {
  const [store] = await opened(listing(FEATURES))
  const host = await mount(store, PROMPT, { last: false })
  expect(menuItems()).not.toContain("Retry")
  expect(host.querySelector('[data-testid="row-details"]')?.getAttribute("aria-label")).toBe(`Actions for prompt · ${TEXT}`)
})

test("the revert dialog and result do not promise Undo when unsupported", async () => {
  const [store, agent] = await opened(listing(FEATURES.filter((feature) => feature !== UNREVERT_FEATURE)))
  agent.answers[SESSION_REVERT] = { status: "applied" }
  await mount(store, PROMPT)
  const trigger = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === "Revert…")!
  await act(async () => trigger.click())
  const dialog = document.querySelector('[role="dialog"]')!
  expect(dialog.textContent).not.toContain("You can undo it")
  const shown = toastsFromNow()
  const confirm = [...dialog.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent === "Revert")!
  await act(async () => confirm.click())
  const notice = shown().find((entry) => "title" in entry && entry.title === restoreText("applied"))!
  expect("action" in notice ? notice.action : null).toBeFalsy()
})

test.each([["Copy response", `First\n\n${TEXT}`], ["Copy this message", TEXT]])("%s in a multipart reply", async (label, expected) => {
  const [store] = await opened(listing(FEATURES))
  const transcript = reduce(emptySession(SESSION, null), [
    { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: "prompt", content: { type: "text", text: "Go" } } },
    { type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: "first", content: { type: "text", text: "First" } } },
    { type: "update", update: { sessionUpdate: "agent_message_chunk", messageId: MESSAGE, content: { type: "text", text: TEXT } } },
  ])
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  const writeText = mock(async (_text: string) => undefined)
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } })
  try {
    const container = document.body.appendChild(document.createElement("div"))
    root = createRoot(container)
    await act(async () => root!.render(<StoreContext value={store}><TranscriptContext value={fixedTranscript(transcript)}><ChatRowMenu rowKey={REPLY.key} facts={[]} label="reply" placement="gutter" open /></TranscriptContext></StoreContext>))
    const button = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(node => node.textContent === label)!
    await act(async () => button.click())
    expect(writeText).toHaveBeenCalledWith(expected)
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original)
    else Reflect.deleteProperty(navigator, "clipboard")
  }
})

test.each(["raw", "content", "structured"])("Copy output prefers %s in the available output chain", async (source) => {
  const [store] = await opened(listing(FEATURES))
  const structured = { Plain: { text: "structured output" } }
  const item: ToolItem = { ...TOOL, call: { ...TOOL.call,
    rawOutput: source === "raw" ? "raw output" : null,
    content: source === "structured" ? [] : [{ type: "content", content: { type: "text", text: "content output" } }],
    structured: { output: structured },
  } }
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  const writeText = mock(async (_text: string) => undefined)
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } })
  try {
    await mount(store, item)
    const button = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === "Copy output")!
    await act(async () => button.click())
    expect(writeText).toHaveBeenCalledWith(source === "structured" ? JSON.stringify(structured, null, 2) : `${source} output`)
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original)
    else Reflect.deleteProperty(navigator, "clipboard")
  }
})

test("a failed Copy output names the output, not the button", async () => {
  const [store] = await opened(listing(FEATURES))
  const original = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async () => { throw new Error("Refused") } } })
  try {
    await mount(store, TOOL)
    const shown = toastsFromNow()
    const button = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === "Copy output")!
    await act(async () => button.click())
    expect(shown().some((entry) => "title" in entry && entry.title === couldNotCopy("Output"))).toBe(true)
  } finally {
    if (original) Object.defineProperty(navigator, "clipboard", original)
    else Reflect.deleteProperty(navigator, "clipboard")
  }
})

async function mount(store: AppStore, item: MessageItem | ToolItem, { nested = false, childConversation = false, sideThread = false, last = true, serviceSessionId = SESSION, rootSessionId, lane }: { nested?: boolean; childConversation?: boolean; sideThread?: boolean; last?: boolean; serviceSessionId?: string; rootSessionId?: string; lane?: string } = {}) {
  const base = reduce(emptySession(SESSION, null), [{ type: "update", update: { sessionUpdate: "user_message_chunk", messageId: last ? MESSAGE : `${MESSAGE}-later`, content: { type: "text", text: TEXT } } }])
  const transcript = { ...base, entities: { ...base.entities, [item.key]: item } }
  store.setState({ sessions: { ...store.getState().sessions, [SESSION]: { ...store.getState().sessions[SESSION], turns: transcript.turns, entities: transcript.entities } } })
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root!.render(<StoreContext value={store}><ServicesContext value={{ sessionId: serviceSessionId, rootSessionId, childConversation, sideThread, lane }}><TranscriptContext value={fixedTranscript(transcript)}><ChatRowMenu rowKey={item.key} facts={[]} label="row" placement="gutter" nested={nested} /></TranscriptContext></ServicesContext></StoreContext>))
  await act(async () => container.querySelector("button")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })))
  return container
}

const menuItems = () => [...document.querySelectorAll(`${PANEL} [role="menuitem"]`)].map((node) => {
  const copy = node.cloneNode(true) as Element
  copy.querySelector('[data-slot="dropdown-menu-shortcut"]')?.remove()
  return copy.textContent
})

test.each(ANCHORS)("fork and revert send the same anchor for %o", async (item, anchor) => {
  const [store, agent] = await opened(listing(FEATURES))
  agent.answers[FORK_METHOD] = { sessionId: CHILD, _meta: { caudra: { features: FEATURES, pendingRevert: false } } }
  agent.answers[SESSION_REVERT] = { status: "rewound" }
  await mount(store, item)
  const label = item === PROMPT ? "Fork before this prompt" : "Fork here"
  const button = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === label)!
  expect(button).toBeDefined()
  await act(async () => button.click())
  await until(() => agent.requests(FORK_METHOD).length > 0)
  expect(agent.requests(FORK_METHOD)[0]).toMatchObject({ sessionId: SESSION, at: anchor })
  expect(agent.requests(FORK_METHOD)[0]).not.toHaveProperty("messageId")
  await store.getState().revert(SESSION, rowAnchor(item)!, "conversation")
  expect(agent.requests(SESSION_REVERT)).toEqual([{ sessionId: SESSION, at: anchor, mode: "conversation" }])
})

test("the row's button, not its menu heading, opened the quote picker", async () => {
  const [store] = await opened(listing(FEATURES))
  const container = await mount(store, REPLY)
  const quote = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent === QUOTE_ELSEWHERE)!
  await act(async () => quote.focus())
  expect(invoker() === container.querySelector('[data-testid="row-details"]')).toBe(true)
})

test("Fork gives no focus back to its row, whose pane would then take the fork's place", async () => {
  const [store, agent] = await opened(listing(FEATURES))
  agent.answers[FORK_METHOD] = { sessionId: CHILD, _meta: { caudra: { features: FEATURES, pendingRevert: false } } }
  const container = await mount(store, PROMPT)
  const trigger = container.querySelector('[data-testid="row-details"]')
  const fork = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === "Fork before this prompt")!
  await act(async () => fork.click())
  await until(() => document.querySelector(PANEL) === null && agent.requests(FORK_METHOD).length > 0)
  expect(document.activeElement === trigger).toBe(false)
})

test("old prompt Fork uses messageId, and prompt Revert is hidden", async () => {
  const [store, agent] = await opened(listing([FORK_FEATURE]))
  agent.answers[FORK_METHOD] = { sessionId: CHILD }
  await mount(store, PROMPT)
  expect(menuItems()).not.toContain("Revert…")
  const fork = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === "Fork before this prompt")!
  await act(async () => fork.click())
  await until(() => agent.requests(FORK_METHOD).length > 0)
  expect(agent.requests(FORK_METHOD)[0]).toMatchObject({ sessionId: SESSION, messageId: MESSAGE })
  expect(agent.requests(FORK_METHOD)[0]).not.toHaveProperty("at")
})

test("tool menus offer command and output copies, nested tools have no history actions", async () => {
  const [store] = await opened(listing(FEATURES))
  await mount(store, TOOL, { nested: true })
  expect(menuItems()).toEqual([OPEN_OUTPUT, "Copy command", "Copy output", "Review passages"])
  expect(document.querySelector(PANEL)?.textContent).toContain("Fork and revert work from the main chat.")
})

test("a running shell in a child's conversation stops, once confirmed, by its call in that child", async () => {
  const [store, agent] = await opened(listing([...FEATURES, SHELL_CONTROL_FEATURE]))
  agent.answers[SHELL_STOP] = {}
  await mount(store, { ...TOOL, call: { ...TOOL.call, execution: "running" } }, { childConversation: true, serviceSessionId: `${SESSION}/${CHILD}`, rootSessionId: SESSION, lane: CHILD })
  expect(menuItems().slice(0, 3)).toEqual([OPEN_OUTPUT, BACKGROUND_CHILD, STOP_COMMAND])
  await act(async () => document.querySelector<HTMLElement>('[data-testid="stop-shell"]')!.click())
  await act(async () => document.querySelector<HTMLElement>('[data-testid="confirm-stop-shell"]')!.click())
  await until(() => agent.requests(SHELL_STOP).length > 0)
  expect(agent.requests(SHELL_STOP)).toEqual([{ sessionId: SESSION, toolCallId: CALL, subagentId: CHILD }])
})

test("a shell in a side thread opens no output", async () => {
  const [store] = await opened(listing([...FEATURES, SHELL_CONTROL_FEATURE]))
  await mount(store, { ...TOOL, call: { ...TOOL.call, execution: "running" } }, { sideThread: true })
  expect(menuItems()).not.toContain(OPEN_OUTPUT)
})

test("a child's own session id does not enable main-chat actions", async () => {
  const [store] = await opened(listing(FEATURES))
  await mount(store, REPLY, { childConversation: true })
  expect(menuItems()).toEqual(["Copy response", "Review passages"])
})

test("a side thread's prompt copies, reviews and cites, but never edits, forks or reverts", async () => {
  const [store] = await opened(listing(FEATURES))
  await mount(store, PROMPT, { sideThread: true })
  expect(menuItems()).toEqual(["Copy", "Review passages", CITE_LABEL, QUOTE_ELSEWHERE])
  expect(document.querySelector(PANEL)?.textContent).toContain(NESTED_NOTE)
})

test("review from a child's real session id collects notes for the parent composer", async () => {
  const [store] = await opened(listing(FEATURES))
  await mount(store, REPLY, { childConversation: true, serviceSessionId: CHILD, rootSessionId: SESSION })
  const review = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((node) => node.textContent === "Review passages")!
  await act(async () => review.click())
  const panel = document.querySelector('[role="dialog"]')!
  const add = [...panel.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent === "Add note")!
  await act(async () => add.click())
  const input = panel.querySelector("textarea")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, TEXT)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  const save = [...panel.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent === "Save")!
  await act(async () => save.click())
  expect(store.getState().reviewNotes[SESSION]).toHaveLength(1)
  expect(store.getState().reviewNotes[SESSION][0].source.key).toContain(CHILD)
  expect(store.getState().reviewNotes[CHILD]).toBeUndefined()
})

test("file tools retain workbench and full-output links with menu semantics", async () => {
  const [store] = await opened(listing(FEATURES))
  const item: ToolItem = { ...TOOL, call: { ...TOOL.call, toolName: "file_read", kind: "read", rawInput: { filePath: "notes.md" }, structured: { output: { ReadCode: { path: "notes.md", lines: [TEXT], start_line: 1, total_lines: 1, instructions: null } } } } }
  await mount(store, item)
  const links = [...document.querySelectorAll<HTMLAnchorElement>(`${PANEL} a[role="menuitem"]`)]
  expect(links.map((link) => link.textContent)).toEqual(["Open in workbench"])
  expect(links.every((link) => link.getAttribute("href")?.includes("notes.md"))).toBe(true)
})

test("pending revert comes from new/load/fork metadata and notifications, malformed notifications are ignored", async () => {
  const agent = listing(FEATURES)
  agent.answers["session/new"] = { sessionId: SESSION, _meta: { caudra: { features: FEATURES, pendingRevert: true } } }
  const [store] = await opened(agent)
  expect(controlsOf(store.getState(), SESSION).pendingRevert).toBe(true)
  agent.push({ method: REVERT_PENDING, params: { sessionId: SESSION, pending: false } })
  await until(() => !controlsOf(store.getState(), SESSION).pendingRevert)
  agent.push({ method: REVERT_PENDING, params: { sessionId: SESSION, pending: true } })
  await until(() => controlsOf(store.getState(), SESSION).pendingRevert)
  expect(revertPendingSchema.safeParse({ sessionId: SESSION, pending: "false" }).success).toBe(false)
  expect(pendingRevertOf({ caudra: { pendingRevert: "true" } })).toBe(false)
  store.getState().receiveSessionMeta(SESSION, { caudra: { features: FEATURES, pendingRevert: false } })
  expect(controlsOf(store.getState(), SESSION).pendingRevert).toBe(false)
  store.getState().receiveFork(CHILD, { caudra: { features: FEATURES, pendingRevert: true } })
  expect(controlsOf(store.getState(), CHILD).pendingRevert).toBe(true)
})
