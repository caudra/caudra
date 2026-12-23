import { afterEach, expect, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toastsFromNow } from "#web/test/toasts"

import { btwEndedSchema, type BtwEnded, type SuggestQuestion } from "@/acp/btw"
import { BTW_CATCHUP_FEATURE, BTW_NEW_THREAD_FEATURE, BTW_SUGGEST_FEATURE, BTW_SUMMARIZE_FEATURE, BTW_TASKS_FEATURE, type AskedQuestion } from "@/acp/controls"
import BtwPanel, { ASK_ABOUT_FORM } from "#web/btw/panel"
import { sideCommandRefusal } from "@/btw/commands"
import { BTW_STILL_ANSWERING, EMPTY_THREAD, reduceBtw, type BtwAction, type BtwOrigin } from "@/btw/reducer"
import {
  ANSWERING,
  ASK,
  askedFrom,
  filledAnswers,
  NO_SUGGESTION,
  NOTHING_TO_SUMMARIZE,
  RESULT_ACTIONS,
  SIDE_THREAD,
  SUMMARY_ACTIONS,
  UNSUGGESTABLE,
} from "@/btw/words"
import { emptySession } from "@/chat/reducer"
import type { Ask } from "@/chat/types"
import type { Draft } from "@/composer/draft"
import { pasteLabel } from "@/composer/pastes"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { SAVE } from "#web/composer/paste-editor-dialog"
import { prefillText } from "@/status/prefill-words"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"
import { ABOUT_PLAN } from "@/store/btw"
import { clickButton, openChip, paste, pasteEditor, settled, typeInEditor } from "#web/test/paste-chips"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const SESSION = "s1"
const DIR = "/proj"
const KEY = "local"
const ASKED = "which one is TypeScript?"
const NEXT = "hold this side answer"
const OTHER = "what changed since then?"
const OTHER_ASIDE = "other"
const INPUT = '[data-testid="btw-input"]'
const BUSY = '[data-testid="btw-busy"]'
const NEW_THREAD = "New thread"
const FORM = "About: 1/1 · Region\nWhich region?\n(single answer)\n- eu\n- us"
const TASK = "task-1"
const REGION: AskedQuestion = {
  question: "Which region?",
  header: "Region",
  options: ["eu", "us"].map((label) => ({ label, description: "" })),
  multiple: false,
  optional: false,
  default: [],
}
const QUESTIONS: SuggestQuestion[] = [{ labels: ["eu", "us"], multiple: false, typed: false }]
const WAITING: Ask = { kind: "question", requestId: 7, nativeId: "q", message: "", questions: [REGION], source: null, subagentId: TASK }
const SUMMARIZING = [BTW_TASKS_FEATURE, BTW_SUMMARIZE_FEATURE, BTW_SUGGEST_FEATURE]
const SUMMARY = "summary"
const USE = '[data-testid="btw-use"]'
const NEXT_FORM: Ask = { ...WAITING, requestId: 8, nativeId: "q2" }
const OTHER_TASK = "task-2"
const TASK_ASIDE = "task-aside"
const FOREIGN_ASIDE = "foreign"
const CLARIFY_ASIDE = "clarify"
const [ANSWERED, , , SUGGESTED]: BtwEnded[] = btwEndedSchema
  .array()
  .parse(JSON.parse(readFileSync(new URL("../chat/fixtures/acp/btw-ended.json", import.meta.url), "utf8")))
const ASKED_ABOUT_TASK: BtwAction[] = [
  { type: "asked", key: TASK_ASIDE, question: NEXT, taskId: TASK },
  { type: "accepted", key: TASK_ASIDE, asideId: TASK_ASIDE },
  { type: "ended", ended: { ...ANSWERED, asideId: TASK_ASIDE, taskId: TASK } },
]
const FOREIGN_TASK_RUN: BtwAction = { type: "ended", ended: { ...ANSWERED, asideId: FOREIGN_ASIDE, taskId: OTHER_TASK } }
const CLARIFIED: BtwAction[] = [
  { type: "asked", key: CLARIFY_ASIDE, question: NEXT, taskId: OTHER_TASK, clarifying: true },
  { type: "accepted", key: CLARIFY_ASIDE, asideId: CLARIFY_ASIDE },
  { type: "ended", ended: { ...ANSWERED, asideId: CLARIFY_ASIDE, taskId: OTHER_TASK, clarifying: true } },
]
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** A store showing session `SESSION` with its side panel open, one question
 * still being answered, and its asks going to `askBtw`. */
function answering(askBtw: AppState["askBtw"]): AppStore {
  const store = createAppStore({
    fetch: async () => Response.json({}),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const thread = [
    { type: "asked" as const, key: KEY, question: ASKED },
    { type: "accepted" as const, key: KEY, asideId: ANSWERED.asideId },
  ].reduce(reduceBtw, EMPTY_THREAD)
  store.setState({
    chatConnection: "open",
    sessions: { [SESSION]: { ...emptySession(SESSION, DIR), readiness: "ready" } },
    btwOpen: SESSION,
    btwThreads: { [SESSION]: thread },
    askBtw,
  })
  return store
}

function type(container: HTMLElement, text: string) {
  const input = container.querySelector<HTMLTextAreaElement>(INPUT)!
  const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!
  act(() => {
    setValue.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

function press(container: HTMLElement, key = "Enter") {
  act(() => {
    container.querySelector(INPUT)!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }))
  })
}

function render(store: AppStore): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <TooltipProvider>
          <BtwPanel sessionId={SESSION} />
        </TooltipProvider>
      </StoreContext.Provider>
    )
  )
  return container
}

test("a question typed while the last one is answered says why it waits, then asks once it ends", () => {
  const askBtw = mock(async (_sessionId: string, _question: string, _taskId?: string, _about?: string) => undefined)
  const store = answering(askBtw)
  const container = render(store)

  type(container, NEXT)
  press(container)

  expect(askBtw).not.toHaveBeenCalled()
  expect(container.querySelector<HTMLTextAreaElement>(INPUT)!.value).toBe(NEXT)
  expect(container.querySelector(BUSY)?.textContent).toBe(BTW_STILL_ANSWERING)
  const editor = container.querySelector(".composer-editor")!
  expect(editor.querySelector('button[aria-label="Stop"]')).not.toBeNull()
  expect(editor.querySelector('button[type="submit"]')).toBeNull()
  act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED }))
  expect(container.querySelector(BUSY)).toBeNull()
  expect(editor.querySelector('button[aria-label="Stop"]')).toBeNull()
  expect(button(editor, ASK)?.disabled).toBe(false)
  press(container)
  expect(askBtw.mock.calls).toEqual([[SESSION, NEXT, undefined]])
})

/** The panel of `store`'s session opened about `WAITING`, which `settled` takes away again,
 * where a suggestion may fill `questions`. */
function openedAbout(store: AppStore, settled: boolean, questions?: SuggestQuestion[], features = [BTW_TASKS_FEATURE]) {
  const session = store.getState().sessions[SESSION]!
  act(() => {
    store.getState().patchControls(SESSION, { features })
    store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED })
    store.setState({ sessions: { [SESSION]: { ...session, asks: [WAITING] } } })
    store.getState().setBtwOpen(SESSION, { requestId: WAITING.requestId, context: FORM, taskId: TASK, ...(questions && { questions }) })
  })
  if (settled) act(() => store.setState({ sessions: { [SESSION]: session } }))
}

test.each<[string, boolean, Parameters<AppState["askBtw"]>, boolean]>([
  ["while the question waits, about its form over the asker's task", false, [SESSION, NEXT, TASK, FORM], true],
  ["once the question is settled, about the conversation", true, [SESSION, NEXT, undefined], false],
])("a panel opened about a question asks %s", (_name, settled, call, aboutForm) => {
  const askBtw = mock<AppState["askBtw"]>(async () => undefined)
  const store = answering(askBtw)
  openedAbout(store, settled)
  const container = render(store)

  expect(container.querySelector<HTMLTextAreaElement>(INPUT)!.placeholder === ASK_ABOUT_FORM).toBe(aboutForm)
  type(container, NEXT)
  press(container)

  expect(askBtw.mock.calls).toEqual([call])
})

test.each([
  [[], true],
  [[BTW_TASKS_FEATURE], false],
  [[BTW_TASKS_FEATURE, BTW_NEW_THREAD_FEATURE], true],
])("a session listing %j offers a new thread: %p", (features, offered) => {
  const store = answering(mock(async () => undefined))
  act(() => store.getState().patchControls(SESSION, { features }))
  const container = render(store)

  const buttons = [...container.querySelectorAll("button")].map((button) => button.textContent)
  expect(buttons.includes(NEW_THREAD)).toBe(offered)
})

test("a new thread started from its button leaves the keyboard in the question box", () => {
  const store = answering(mock(async () => undefined))
  act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED }))
  const container = render(store)
  const input = container.querySelector<HTMLTextAreaElement>(INPUT)!
  const start = button(container, NEW_THREAD)!
  start.focus()

  act(() => start.click())

  expect(store.getState().btwThreads[SESSION]?.exchanges).toEqual([])
  expect(start.disabled).toBe(true)
  expect(document.activeElement).toBe(input)
})

const PASTED = "first line\nsecond line\nthird line"
const EDITED_PASTE = "first line\nsecond line"
const MAIN: Draft = { text: pasteLabel({ id: 1, text: PASTED }), attachments: [], pastes: [{ id: 1, text: PASTED }] }

/** The side panel of an idle session, ready to ask, with `MAIN` waiting in the main composer. */
function idle(askBtw: AppState["askBtw"]): [AppStore, HTMLTextAreaElement] {
  const store = answering(askBtw)
  act(() => {
    store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED })
    store.getState().setDraft(SESSION, MAIN)
  })
  return [store, render(store).querySelector<HTMLTextAreaElement>(INPUT)!]
}

test("the thread is one conversation whose prompts say who asked, how each ended, and where the thread started over", () => {
  const store = answering(mock(async () => undefined))
  const { sessionId, controller, threadId } = ANSWERED
  act(() => {
    store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED })
    store.getState().receiveBtw(SESSION, { type: "started", started: { sessionId, asideId: OTHER_ASIDE, threadId: threadId! + 1, controller, question: OTHER } })
  })
  const container = render(store)

  expect(container.querySelector('[role="log"]')?.getAttribute("aria-label")).toBe(SIDE_THREAD)
  const exchanges = [...container.querySelectorAll('[data-testid="btw-exchange"]')]
  expect(exchanges.map((exchange) => exchange.getAttribute("data-outcome"))).toEqual(["answered", "pending"])
  expect(exchanges[0].textContent).toContain(ASKED)
  expect(exchanges[1].querySelector('[data-testid="btw-from"]')?.textContent).toBe(askedFrom(controller!.label))
  expect(container.querySelector('[data-testid="agent-message"]')?.textContent).toContain(ANSWERED.answer)
  expect(container.querySelectorAll('[data-testid="btw-thread-break"]')).toHaveLength(1)
  expect(container.querySelector('[data-testid="user-message"]')).toBeNull()
  expect(container.querySelector('[role="status"]')?.textContent).toBe(ANSWERING)
})

test("session updates render thinking and a file card that pages with the parent session and aside call id", async () => {
  const store = answering(mock(async () => undefined))
  const page = JSON.stringify({ Plain: { text: "paged answer" } })
  const outputPage = mock<AppState["outputPage"]>(async (_session, _id, handle, offset) => ({ handle, offset, text: page, bytes: page.length, nextOffset: null }))
  store.setState({ outputPage })
  const origin = { sessionId: SESSION, asideId: ANSWERED.asideId, type: "session" as const }
  const toolCallId = "aside-read"
  const card = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Read", family: "file_read" }
  for (const update of [
    { sessionUpdate: "agent_thought_chunk", messageId: "a1", content: { type: "text", text: "Check the file" } },
    { sessionUpdate: "tool_call", toolCallId, title: "src/retry.rs", status: "in_progress", _meta: { caudra: { toolName: "file_read", card } } },
    { sessionUpdate: "tool_call_update", toolCallId, status: "completed", _meta: { caudra: { output: { deferred: true, bytes: page.length, handle: "large" } } } }
  ] as const) store.getState().receiveBtw(SESSION, { type: "update", update: { ...origin, update } })
  const container = render(store)
  expect(container.querySelector('[data-testid="thought"]')).not.toBeNull()
  const tool = container.querySelector('[data-testid="tool-card"][data-tool="file_read"]')!
  expect(tool.getAttribute("data-status")).toBe("succeeded")
  await act(async () => tool.querySelector<HTMLButtonElement>(".tool-toggle")!.click())
  expect(outputPage.mock.calls).toEqual([[SESSION, toolCallId, "large", 0]])
  expect(tool.textContent).toContain("paged answer")
})

test("a question shows its prefill in place of the wait, and its focus moves to the question box as the response starts", () => {
  const store = answering(mock(async () => undefined))
  const container = render(store)
  const origin = { sessionId: SESSION, asideId: ANSWERED.asideId }
  const progress = { processed: 1_000, total: 4_000, cache: 500 }
  const read = () => act(() => store.getState().receiveBtw(SESSION, { type: "update", update: { ...origin, type: "event", notification: {
    sessionId: SESSION, runId: null, event: { type: "prompt_progress", ...progress }
  } } }))
  const bar = () => container.querySelector<HTMLElement>('[data-testid="prefill-bar"]')
  const strip = () => container.querySelector('[data-testid="btw-strip"]')
  expect(bar()).toBeNull()
  expect(strip()?.textContent).toBe(ANSWERING)

  read()
  expect(bar()?.getAttribute("aria-valuetext")).toBe(prefillText(progress))
  expect(strip()?.textContent).not.toContain(ANSWERING)
  act(() => bar()!.focus())
  act(() => store.getState().receiveBtw(SESSION, { type: "update", update: { ...origin, type: "session", update: {
    sessionUpdate: "tool_call", toolCallId: "aside-read", title: "src/retry.rs", status: "in_progress"
  } } }))
  expect(bar()).toBeNull()
  expect(document.activeElement === container.querySelector(INPUT)).toBe(true)

  read()
  expect(bar()).not.toBeNull()
  act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED }))
  expect(strip()).toBeNull()
})

test("a running side batch shows its child before the answer ends", () => {
  const store = answering(mock(async () => undefined))
  const origin = { sessionId: SESSION, asideId: ANSWERED.asideId }
  const receive = store.getState().receiveBtw
  const id = "aside-batch"
  receive(SESSION, { type: "update", update: { ...origin, type: "session", update: {
    sessionUpdate: "tool_call", toolCallId: id, title: "Read files", status: "in_progress", _meta: { caudra: { toolName: "batch" } }
  } } })
  const panel = render(store)
  const child = '[data-testid="nested-call"][data-tool="file_read"]'
  expect(panel.querySelector(child)).toBeNull()
  act(() => receive(SESSION, { type: "update", update: { ...origin, type: "event", notification: {
    sessionId: SESSION, runId: null, event: { type: "batch_progress", id, index: 0,
      entry: { tool: "file_read", effect: "read_only", summary: "src/retry.rs", status: "Running" } }
  } } }))
  expect(panel.querySelector(child)?.getAttribute("data-status")).toBe("running")
})

test("a running side batch shows a call its snippet makes before the snippet ends", () => {
  const store = answering(mock(async () => undefined))
  const origin = { sessionId: SESSION, asideId: ANSWERED.asideId }
  const receive = store.getState().receiveBtw
  const id = "aside-batch"
  const event = (event: object) => receive(SESSION, { type: "update", update: { ...origin, type: "event", notification: { sessionId: SESSION, runId: null, event: event as never } } })
  receive(SESSION, { type: "update", update: { ...origin, type: "session", update: {
    sessionUpdate: "tool_call", toolCallId: id, title: "Run a snippet", status: "in_progress", _meta: { caudra: { toolName: "batch" } }
  } } })
  event({ type: "batch_progress", id, index: 0, entry: { tool: "code", effect: "mutating", summary: "Run the tests", status: "Running" } })
  const panel = render(store)
  const call = '[data-testid="nested-call"][data-tool="shell"]'
  expect(panel.querySelector(call)).toBeNull()
  act(() => event({ type: "code_progress", id: `${id}:0`, index: 0, call: {
    server: "caudra", tool: "shell", title: "cargo test", input: {}, status: "running", hosted: { tool: "shell", effect: "mutating" }
  } }))
  expect(panel.querySelector(call)?.getAttribute("data-status")).toBe("running")
})

test.each([true, false])("a side answer shows decision chips only where the session shows decisions: %p", (showDecisions) => {
  const store = answering(mock(async () => undefined))
  act(() => store.getState().patchControls(SESSION, { showDecisions }))
  const origin = { sessionId: SESSION, asideId: ANSWERED.asideId }
  const toolCallId = "aside-shell"
  const receive = store.getState().receiveBtw
  receive(SESSION, { type: "update", update: { ...origin, type: "session", update: {
    sessionUpdate: "tool_call", toolCallId, title: "cargo test", status: "in_progress", _meta: { caudra: { toolName: "shell" } }
  } } })
  receive(SESSION, { type: "update", update: { ...origin, type: "event", notification: { sessionId: SESSION, runId: null, event: {
    type: "decision", feature: "shell_effect", anchor: { tool: toolCallId }, mode: "enforce", outcome: "acted", summary: "Shell can write", details: []
  } } } })
  const panel = render(store)
  expect(panel.querySelector('[data-testid="tool-card"]')).not.toBeNull()
  expect(panel.querySelector(".decision-chips") !== null).toBe(showDecisions)
})

test("the palette completes new, catch-up and custom commands, and Escape dismisses it before the panel", () => {
  const [store, input] = idle(mock(async () => undefined))
  act(() => {
    store.getState().patchControls(SESSION, { features: [BTW_CATCHUP_FEATURE] })
    store.setState({ commands: { [SESSION]: [
      { name: "project:review", description: "Review", _meta: { caudra: { custom: true } } },
      { name: "compact", description: "Compact" }
    ] } })
  })
  const panel = input.closest<HTMLElement>("aside")!
  type(panel, "/")
  expect([...panel.querySelectorAll('[role="option"]')].map((option) => option.firstChild?.textContent)).toEqual(["/new", "/catchup", "/project:review"])
  press(panel, "ArrowUp")
  press(panel, "Tab")
  expect(input.value).toBe("/project:review ")
  type(panel, "/new")
  press(panel)
  expect(input.value).toBe("/new ")
  press(panel)
  expect(store.getState().btwThreads[SESSION]).toEqual({ fresh: true, exchanges: [] })
  type(panel, "/")
  press(panel, "Escape")
  expect(panel.querySelector('[role="listbox"]')).toBeNull()
  expect(store.getState().btwOpen).toBe(SESSION)
  press(panel, "Escape")
  expect(store.getState().btwOpen).toBeNull()
})

test("a refused command keeps the draft; catch-up sends the focus", () => {
  const ask = mock<AppState["askBtw"]>(async () => undefined)
  const [store, input] = idle(ask)
  act(() => {
    store.getState().patchControls(SESSION, { features: [BTW_CATCHUP_FEATURE] })
    store.setState({ commands: { [SESSION]: [{ name: "compact", description: "Compact" }] } })
  })
  const panel = input.closest<HTMLElement>("aside")!
  const shown = toastsFromNow()
  type(panel, "/compact")
  press(panel)
  expect(shown()).toMatchObject([{ type: "error", title: sideCommandRefusal("compact") }])
  expect(input.value).toBe("/compact")
  type(panel, "/catchup x")
  press(panel)
  expect(ask.mock.calls).toEqual([[SESSION, "", undefined, undefined, { catchUp: "x" }]])
})

test("a clarification asks slash commands literally without showing the palette", () => {
  const ask = mock<AppState["askBtw"]>(async () => undefined)
  const store = answering(ask)
  openedAbout(store, false)
  const container = render(store)
  type(container, "/new")
  expect(container.querySelector('[role="listbox"]')).toBeNull()
  press(container)
  expect(ask.mock.calls).toEqual([[SESSION, "/new", TASK, FORM]])
})

test("a long paste folds into a chip in the side question, which asks with the text expanded", () => {
  const askBtw = mock(async (_sessionId: string, _question: string, _taskId?: string, _about?: string) => undefined)
  const [, input] = idle(askBtw)

  paste(input, PASTED)
  const folded = input.value
  act(() => void input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })))

  expect(folded).toBe(pasteLabel({ id: 1, text: PASTED }))
  expect(askBtw.mock.calls).toEqual([[SESSION, PASTED, undefined]])
})

function button(container: ParentNode, label: string): HTMLButtonElement | undefined {
  return [...container.querySelectorAll<HTMLButtonElement>("button")].find((each) => each.textContent === label)
}

function planWaits(store: AppStore) {
  act(() => {
    store.setState({ statuses: { [SESSION]: { session: SESSION, state: { blocked: "plan" }, holder: "server", subagents: [], more: 0 } } })
    store.getState().setBtwOpen(SESSION, ABOUT_PLAN)
  })
}

/** A summary for `summary` this tab asked for, for `WAITING`'s form if a question's, which
 * ended as `ended` does. */
function summarized(store: AppStore, summary: BtwOrigin, ended: BtwEnded) {
  const { receiveBtw } = store.getState()
  const requestId = summary === "question" ? WAITING.requestId : undefined
  act(() => {
    receiveBtw(SESSION, { type: "asked", key: SUMMARY, question: "", summary, requestId })
    receiveBtw(SESSION, { type: "accepted", key: SUMMARY, asideId: OTHER_ASIDE })
    receiveBtw(SESSION, { type: "ended", ended: { ...ended, asideId: OTHER_ASIDE } })
  })
}

test.each<[string, (store: AppStore) => void, string, Parameters<AppState["askBtw"]>]>([
  ["the chat", () => undefined, SUMMARY_ACTIONS.chat, [SESSION, "", undefined, undefined, { summarize: "chat" }]],
  ["the waiting plan", planWaits, SUMMARY_ACTIONS.plan, [SESSION, "", undefined, undefined, { summarize: "plan" }]],
  ["a question form", (store) => openedAbout(store, false, QUESTIONS, SUMMARIZING), SUMMARY_ACTIONS.question, [SESSION, "", TASK, FORM, { suggest: QUESTIONS, requestId: WAITING.requestId }]],
])("a panel opened from %s offers its summary, as a button and as /summarize", (_name, open, label, call) => {
  const ask = mock<AppState["askBtw"]>(async () => undefined)
  const [store, input] = idle(ask)
  act(() => store.getState().patchControls(SESSION, { features: SUMMARIZING }))
  open(store)
  const panel = input.closest<HTMLElement>("aside")!

  act(() => button(panel, label)!.click())
  type(panel, "/summarize")
  act(() => button(panel, ASK)!.click())

  expect(ask.mock.calls).toEqual([call, call])
  expect(input.value).toBe("")
})

test.each<[string, string[], (store: AppStore) => void]>([
  ["a session that lists no summary", [BTW_TASKS_FEATURE], () => undefined],
  ["a form where the session suggests no answer", [BTW_TASKS_FEATURE, BTW_SUMMARIZE_FEATURE], (store) => openedAbout(store, false, QUESTIONS, [BTW_TASKS_FEATURE, BTW_SUMMARIZE_FEATURE])],
  ["a server's form", SUMMARIZING, (store) => openedAbout(store, false, undefined, SUMMARIZING)],
])("%s offers no summary", (_name, features, open) => {
  const [store, input] = idle(mock(async () => undefined))
  act(() => store.getState().patchControls(SESSION, { features }))
  open(store)
  expect(input.closest("aside")!.querySelector('[data-testid="btw-summarize"]')).toBeNull()
})

test.each<[string, (store: AppStore) => void, string]>([
  ["a thread with nothing answered", (store) => act(() => store.getState().receiveBtw(SESSION, { type: "new-thread" })), NOTHING_TO_SUMMARIZE],
  ["a server's form", (store) => openedAbout(store, false, undefined, SUMMARIZING), UNSUGGESTABLE],
  ["a thread that only clarified a form", (store) => act(() => {
    store.getState().receiveBtw(SESSION, { type: "new-thread" })
    for (const action of CLARIFIED) store.getState().receiveBtw(SESSION, action)
  }), NOTHING_TO_SUMMARIZE],
])("/summarize in %s says why it cannot, keeping the line", (_name, open, refusal) => {
  const ask = mock<AppState["askBtw"]>(async () => undefined)
  const [store, input] = idle(ask)
  act(() => store.getState().patchControls(SESSION, { features: SUMMARIZING }))
  open(store)
  const panel = input.closest<HTMLElement>("aside")!
  const shown = toastsFromNow()

  type(panel, "/summarize")
  act(() => button(panel, ASK)!.click())

  expect(ask).not.toHaveBeenCalled()
  expect(shown()).toMatchObject([{ type: "error", title: refusal }])
  expect(input.value).toBe("/summarize")
})

test("the summary waits while an answer streams", () => {
  const store = answering(mock(async () => undefined))
  act(() => store.getState().patchControls(SESSION, { features: SUMMARIZING }))
  expect(button(render(store), SUMMARY_ACTIONS.chat)?.disabled).toBe(true)
})

test.each<BtwOrigin>(["chat", "plan"])("a summary for the %s goes after the message box's draft, unsent, and closes the panel", (origin) => {
  const [store, input] = idle(mock(async () => undefined))
  if (origin === "plan") planWaits(store)
  summarized(store, origin, ANSWERED)
  const session = store.getState().sessions[SESSION]

  const list = input.closest("aside")!.querySelector('[data-testid="message-list"]')!
  act(() => button(list, RESULT_ACTIONS.chat)!.click())

  expect(store.getState().drafts[SESSION]).toEqual({ ...MAIN, text: `${MAIN.text}\n\n${ANSWERED.answer}` })
  expect(store.getState().btwOpen).toBeNull()
  expect(store.getState().sessions[SESSION]).toBe(session)
})

test("a suggestion fills the waiting form and its note with the reasons, unsubmitted, and returns to it", () => {
  const store = answering(mock(async () => undefined))
  openedAbout(store, false, QUESTIONS, SUMMARIZING)
  summarized(store, "question", SUGGESTED)
  const container = render(store)
  const shown = toastsFromNow()

  act(() => button(container, RESULT_ACTIONS.question)!.click())

  const draft = store.getState().askDrafts[SESSION]?.[String(WAITING.requestId)]
  expect(draft).toMatchObject({ answers: [{ picked: ["eu"], typed: "" }], note: `${REGION.header}: ${SUGGESTED.suggestion!.answers[0].why}`, noting: true })
  expect(store.getState().sessions[SESSION]?.asks).toEqual([WAITING])
  expect(store.getState().btwOpen).toBeNull()
  expect(shown()).toMatchObject([{ title: filledAnswers(1) }])
})

test("an answer that did not fit the form offers no Apply and says to copy it", () => {
  const store = answering(mock(async () => undefined))
  openedAbout(store, false, QUESTIONS, SUMMARIZING)
  summarized(store, "question", ANSWERED)
  const container = render(store)

  expect(button(container, RESULT_ACTIONS.question)).toBeUndefined()
  expect(container.querySelector('[data-testid="btw-unmatched"]')?.textContent).toBe(NO_SUGGESTION)
})

test("a summary another tab asked for offers no Use", () => {
  const store = answering(mock(async () => undefined))
  act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: { ...ANSWERED, asideId: OTHER_ASIDE } }))
  expect(render(store).querySelector(USE)).toBeNull()
})

test.each([true, false])("a suggestion for a form settled meanwhile never fills the next form (answered before the switch: %p)", (early) => {
  const store = answering(mock(async () => undefined))
  openedAbout(store, false, QUESTIONS, SUMMARIZING)
  const { receiveBtw } = store.getState()
  const end = () => act(() => receiveBtw(SESSION, { type: "ended", ended: { ...SUGGESTED, asideId: OTHER_ASIDE } }))
  act(() => {
    receiveBtw(SESSION, { type: "asked", key: SUMMARY, question: "", summary: "question", requestId: WAITING.requestId })
    receiveBtw(SESSION, { type: "accepted", key: SUMMARY, asideId: OTHER_ASIDE })
  })
  if (early) end()
  act(() => {
    store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION]!, asks: [NEXT_FORM] } } })
    store.getState().setBtwOpen(SESSION, { requestId: NEXT_FORM.requestId, context: FORM, taskId: TASK, questions: QUESTIONS })
  })
  if (!early) end()
  const container = render(store)

  expect(container.querySelector(USE)).toBeNull()
  expect(container.querySelector('[data-testid="btw-unmatched"]')).toBeNull()
  expect(store.getState().takeBtwResult(SESSION)).toBeNull()
  expect(store.getState().askDrafts[SESSION]?.[String(NEXT_FORM.requestId)]).toBeUndefined()
})

test.each<[string, BtwOrigin, (store: AppStore) => void]>([
  ["a chat summary in a panel opened from the waiting plan", "chat", planWaits],
  ["a plan revision in a panel opened from the chat", "plan", (store) => act(() => store.getState().setBtwOpen(SESSION))],
  ["a chat summary in a panel opened from a form", "chat", (store) => openedAbout(store, false, QUESTIONS, SUMMARIZING)],
])("%s offers no Use", (_name, origin, reopen) => {
  const [store, input] = idle(mock(async () => undefined))
  if (origin === "plan") planWaits(store)
  summarized(store, origin, ANSWERED)
  reopen(store)

  expect(input.closest("aside")!.querySelector(USE)).toBeNull()
  expect(store.getState().takeBtwResult(SESSION)).toBeNull()
  expect(store.getState().drafts[SESSION]).toEqual(MAIN)
})

test.each<[string, BtwAction[], string | undefined]>([
  ["another tab's run about a task", [FOREIGN_TASK_RUN], undefined],
  ["a clarification of a task's form", CLARIFIED, undefined],
  ["a task asked about here, then another tab's run about another task", [...ASKED_ABOUT_TASK, FOREIGN_TASK_RUN], TASK],
  ["a task asked about here, then a clarification", [...ASKED_ABOUT_TASK, ...CLARIFIED], TASK],
])("a chat summary after %s summarizes the side conversation this tab follows", (_name, actions, taskId) => {
  const ask = mock<AppState["askBtw"]>(async () => undefined)
  const [store, input] = idle(ask)
  act(() => {
    store.getState().patchControls(SESSION, { features: SUMMARIZING })
    for (const action of actions) store.getState().receiveBtw(SESSION, action)
  })

  act(() => button(input.closest("aside")!, SUMMARY_ACTIONS.chat)!.click())

  expect(ask.mock.calls).toEqual([[SESSION, "", taskId, undefined, { summarize: "chat" }]])
})

test("saving a chip edited in the side question leaves the main composer's draft alone", async () => {
  const [store, input] = idle(mock(async () => undefined))
  paste(input, PASTED)

  await openChip(input, 0)
  typeInEditor(EDITED_PASTE)
  const save = [...document.querySelectorAll("button")].find((button) => button.textContent === SAVE)!
  act(() => void save.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })))
  clickButton(SAVE)
  await settled(() => pasteEditor() === null && input.value !== MAIN.text)

  expect(input.value).toBe(pasteLabel({ id: 2, text: EDITED_PASTE }))
  expect(store.getState().drafts[SESSION]).toEqual(MAIN)
  expect(store.getState().btwOpen).toBe(SESSION)
})
