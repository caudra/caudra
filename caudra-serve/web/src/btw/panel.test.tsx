import { afterEach, expect, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { btwEndedSchema, type BtwEnded } from "@/acp/btw"
import { BTW_NEW_THREAD_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import BtwPanel, { ASK_ABOUT_FORM } from "#web/btw/panel"
import { BTW_STILL_ANSWERING, EMPTY_THREAD, reduceBtw } from "@/btw/reducer"
import { emptySession } from "@/chat/reducer"
import type { Ask } from "@/chat/types"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const SESSION = "s1"
const DIR = "/proj"
const KEY = "local"
const ASKED = "which one is TypeScript?"
const NEXT = "hold this side answer"
const INPUT = '[data-testid="btw-input"]'
const BUSY = '[data-testid="btw-busy"]'
const NEW_THREAD = "New thread"
const FORM = "About: 1/1 · Region\nWhich region?\n(single answer)\n- eu\n- us"
const TASK = "task-1"
const WAITING: Ask = { kind: "question", requestId: 7, nativeId: "q", message: "", questions: [], source: null, subagentId: TASK }
const [ANSWERED]: BtwEnded[] = btwEndedSchema
  .array()
  .parse(JSON.parse(readFileSync(new URL("../chat/fixtures/acp/btw-ended.json", import.meta.url), "utf8")))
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

function enter(container: HTMLElement) {
  act(() => {
    container.querySelector(INPUT)!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }))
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
        <BtwPanel sessionId={SESSION} />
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
  enter(container)

  expect(askBtw).not.toHaveBeenCalled()
  expect(container.querySelector<HTMLTextAreaElement>(INPUT)!.value).toBe(NEXT)
  expect(container.querySelector(BUSY)?.textContent).toBe(BTW_STILL_ANSWERING)
  act(() => store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED }))
  expect(container.querySelector(BUSY)).toBeNull()
  enter(container)
  expect(askBtw.mock.calls).toEqual([[SESSION, NEXT, undefined]])
})

/** The panel of `store`'s session opened about `WAITING`, which `settled` takes away again. */
function openedAbout(store: AppStore, settled: boolean) {
  const session = store.getState().sessions[SESSION]!
  act(() => {
    store.getState().patchControls(SESSION, { features: [BTW_TASKS_FEATURE] })
    store.getState().receiveBtw(SESSION, { type: "ended", ended: ANSWERED })
    store.setState({ sessions: { [SESSION]: { ...session, asks: [WAITING] } } })
    store.getState().setBtwOpen(SESSION, { requestId: WAITING.requestId, context: FORM, taskId: TASK })
  })
  if (settled) act(() => store.setState({ sessions: { [SESSION]: session } }))
}

test.each<[string, boolean, Parameters<AppState["askBtw"]>, boolean]>([
  ["while the question waits, about its form over the asker's task", false, [SESSION, NEXT, TASK, FORM], true],
  ["once the question is settled, about the conversation", true, [SESSION, NEXT, undefined], false],
])("a panel opened about a question asks %s", (_name, settled, call, aboutForm) => {
  const askBtw = mock(async (_sessionId: string, _question: string, _taskId?: string, _about?: string) => undefined)
  const store = answering(askBtw)
  openedAbout(store, settled)
  const container = render(store)

  expect(container.querySelector<HTMLTextAreaElement>(INPUT)!.placeholder === ASK_ABOUT_FORM).toBe(aboutForm)
  type(container, NEXT)
  enter(container)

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
