import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { activeTab, tabId, type CenterTab } from "@/center/model"
import { itemsOf } from "@/chat/reducer"
import { UNAVAILABLE } from "@/incognito"
import { nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { prefillText } from "@/status/prefill-words"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"
import { RELEASE, TEST_SPACES } from "@/test/spaces"
import { Listeners, type Socket } from "@/transport/socket"
import IncognitoTab, { ALLOW_ONCE, CLOSE_INCOGNITO, FOLLOW_UP, SEND, STOP } from "#web/incognito/incognito-tab"
import SessionStarter, { START_INCOGNITO } from "#web/sessions/session-starter"

const ROOT = "/work/app"
const LINKED = "node_linked" as NodeId
const QUESTION = "What does the build script do?"
const ANSWER = "It compiles the app."
const FOLLOW_UP_TEXT = "And the tests?"
const TOOL = "file_read"
const NEW_CHAT = { kind: "chat-new", nonce: "first" } as const satisfies CenterTab

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

function privateSocket() {
  const listeners = new Listeners()
  const sent: unknown[] = []
  const socket: Socket = {
    readyState: 1,
    binaryType: "arraybuffer",
    send: (data) => sent.push(JSON.parse(String(data))),
    close: () => undefined,
    addEventListener: listeners.add.bind(listeners),
    removeEventListener: listeners.remove.bind(listeners),
  }
  return { socket, sent, open: () => listeners.dispatch("open", {}), say: (update: unknown) => listeners.dispatch("message", { data: JSON.stringify(update) }) }
}

function setup(serving: Set<NodeId> = new Set([SELF_NODE])) {
  spyOn(globalThis, "fetch").mockImplementation((() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch)
  const sockets: ReturnType<typeof privateSocket>[] = []
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: (async (path: string) => {
      const node = [...serving, LINKED].find((candidate) => path.startsWith(`${nodePrefix(candidate)}/incognito`))
      if (node === undefined) return Response.json([])
      if (!serving.has(node)) return new Response(null, { status: 404 })
      return Response.json(path.endsWith("/ticket") ? { ticket: "t" } : { version: 1 })
    }) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    openIncognitoSocket: () => {
      const opened = privateSocket()
      sockets.push(opened)
      return opened.socket
    },
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const newSession = mock(async () => "s-normal")
  const idle = async () => undefined
  store.setState({
    connection: "online", nodeListing: { kind: "listed", nodes: [] }, projectTree: [], newSession,
    followEvents: () => {}, refreshLooked: idle, markLooked: () => {}, refreshProjects: idle, refreshModels: idle,
  })
  store.getState().openCenterTab(NEW_CHAT, { focus: true })
  return { store, sockets, newSession }
}

function render(store: AppStore, element: React.ReactNode) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  const show = (next: React.ReactNode) => act(() => root.render(<StoreContext.Provider value={store}>{next}</StoreContext.Provider>))
  show(element)
  return { container, show }
}

const starter = (node: NodeId) => <SessionStarter place={{ node, cwd: ROOT }} placement={{ bind: tabId(NEW_CHAT) }} offersIncognito />

function write(field: HTMLTextAreaElement, text: string) {
  const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!
  act(() => {
    setValue.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

const settle = () => act(async () => await new Promise((resolve) => setTimeout(resolve, 0)))
const switchOf = (container: HTMLElement) => container.querySelector<HTMLButtonElement>('[data-testid="incognito-switch"]')!
const startButton = (container: HTMLElement) => container.querySelector<HTMLButtonElement>('[data-testid="new-session"]')!
const prompt = (container: HTMLElement) => container.querySelector<HTMLTextAreaElement>('[data-testid="starter-prompt"]')!
const button = (container: HTMLElement, name: string) => [...container.querySelectorAll("button")].find((candidate) => candidate.textContent === name || candidate.getAttribute("aria-label") === name)

test("an incognito chat starts where the new chat tab offers and takes its place, and no session starts", async () => {
  const { store, newSession, sockets } = setup()
  const { container } = render(store, starter(SELF_NODE))
  await settle()

  act(() => switchOf(container).click())
  write(prompt(container), QUESTION)
  expect(startButton(container).textContent).toBe(START_INCOGNITO)
  await act(async () => startButton(container).click())
  await settle()

  const chats = Object.values(store.getState().incognito.getState())
  expect(chats).toHaveLength(1)
  expect(chats[0]).toMatchObject({ node: SELF_NODE, cwd: ROOT, running: true })
  expect(itemsOf(chats[0]!.session)).toMatchObject([{ type: "message", role: "user", text: QUESTION }])
  expect(activeTab(store.getState().center)).toBe(tabId({ kind: "incognito", id: chats[0]!.id }))
  expect(store.getState().center.tabs[tabId(NEW_CHAT)]).toBeUndefined()
  expect(newSession).not.toHaveBeenCalled()
  expect(sockets).toHaveLength(1)
})

test("on a machine that runs no incognito chats the choice stays off and says why", async () => {
  const { store } = setup(new Set())
  const { container } = render(store, starter(SELF_NODE))
  await settle()

  expect(switchOf(container).disabled).toBe(true)
  expect(container.querySelector('[data-testid="incognito-unavailable"]')?.textContent).toBe(UNAVAILABLE)
})

test("incognito and creating a new worktree are mutually exclusive", async () => {
  const { store } = setup()
  store.setState({ projectTree: [{ id: "app", name: "app", root: ROOT, sessions: [], worktrees: [
    { id: "main", branch: "main", root: ROOT, main: true, sessions: [] },
  ] }] })
  const { container } = render(store, starter(SELF_NODE))
  await settle()
  const fresh = button(container, "New worktree")!
  act(() => fresh.click())
  expect(switchOf(container).disabled).toBe(true)
  act(() => fresh.click())
  act(() => switchOf(container).click())
  expect(fresh.disabled).toBe(true)
})

test("moving an incognito start to a machine without it blocks starting rather than starting a session", async () => {
  const { store, newSession } = setup()
  store.setState({ nodeListing: { kind: "listed", nodes: [{
    id: LINKED, label: "Laptop", kind: "remote", online: true,
    instances: [{ instance: "first", process_kind: "tui", pid: 1, app_version: "1", linked_at: 0,
      policy: { revision: 1, paused: false, allow_new_sessions: true, roots: [ROOT], max_permission_mode: "ask", services: [] } }],
    sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
  }] } })
  const { container } = render(store, starter(SELF_NODE))
  await settle()
  act(() => switchOf(container).click())
  write(prompt(container), QUESTION)

  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="place-chip"]')!.click())
  expect(button(container, "Browse folders…")).toBeUndefined()
  await act(async () => container.querySelector<HTMLButtonElement>(`[data-node="${LINKED}"] [data-cwd="${ROOT}"]`)!.click())
  await settle()
  expect(container.querySelector('[data-testid="incognito-unavailable"]')?.textContent).toBe(UNAVAILABLE)
  await act(async () => prompt(container).form!.requestSubmit())

  expect(switchOf(container).getAttribute("aria-checked")).toBe("true")
  expect(startButton(container).disabled).toBe(true)
  expect(newSession).not.toHaveBeenCalled()
  expect(store.getState().incognito.getState()).toEqual({})
})

test("turning incognito off clears what was written for it", async () => {
  const { store } = setup()
  const { container } = render(store, starter(SELF_NODE))
  await settle()
  act(() => switchOf(container).click())
  write(prompt(container), QUESTION)

  act(() => switchOf(container).click())

  expect(prompt(container).value).toBe("")
  expect(startButton(container).textContent).not.toBe(START_INCOGNITO)
})

function chatTab(store: AppStore) {
  const id = store.getState().incognito.start({ node: SELF_NODE, cwd: ROOT, text: QUESTION })
  const tab = { kind: "incognito", id } as const
  store.getState().openCenterTab(tab, { focus: true })
  return { id, tab, view: <IncognitoTab id={tabId(tab)} tab={tab} focused /> }
}

test("a turn streams its answer and tools, asks once for each permission, and takes a follow-up", async () => {
  const { store, sockets } = setup()
  const { id, view } = chatTab(store)
  const { container } = render(store, view)
  await settle()
  const turn = sockets[0]!
  act(() => turn.open())

  act(() => {
    turn.say({ type: "tool", name: TOOL })
    turn.say({ type: "permission", id: "p1", tool: TOOL, detail: "README.md" })
    turn.say({ type: "text", text: ANSWER })
  })
  expect(itemsOf(store.getState().incognito.getState()[id]!.session)).toMatchObject([
    { type: "message", role: "user", text: QUESTION },
    { type: "tool", call: { title: TOOL } },
    { type: "message", role: "agent", text: ANSWER },
  ])
  expect(button(container, STOP)).toBeDefined()
  act(() => button(container, ALLOW_ONCE)!.click())
  act(() => turn.say({ type: "done", answer: ANSWER }))

  expect(turn.sent).toEqual([expect.objectContaining({ question: QUESTION, history: [] }), { type: "permission", id: "p1", allow: true }])
  expect(container.querySelector('[data-testid="incognito-permission"]')).toBeNull()
  write(container.querySelector<HTMLTextAreaElement>(`[aria-label="${FOLLOW_UP}"]`)!, FOLLOW_UP_TEXT)
  await act(async () => button(container, SEND)!.click())
  await settle()
  act(() => sockets[1]!.open())

  expect(sockets[1]!.sent).toEqual([expect.objectContaining({ question: FOLLOW_UP_TEXT, history: [{ question: QUESTION, answer: ANSWER }] })])
  const asked = itemsOf(store.getState().incognito.getState()[id]!.session).filter((item) => item.type === "message" && item.role === "user")
  expect(asked).toMatchObject([{ text: QUESTION }, { text: FOLLOW_UP_TEXT }])
})

test("what a space blocks can be allowed from an incognito chat", async () => {
  const { store, sockets } = setup()
  store.setState({ spaces: TEST_SPACES })
  const { container } = render(store, chatTab(store).view)
  await settle()
  const refusal = { refusal: "blocked", part: "tool", item: TOOL, by: { space: { id: RELEASE, name: "Release" } } }
  const meta = { caudra: { toolName: TOOL, output: { Plain: { text: "", state: { refusal } } } } }
  act(() => sockets[0]!.open())
  act(() => sockets[0]!.say({ type: "session", update: { sessionUpdate: "tool_call", toolCallId: "c1", title: TOOL, status: "failed", _meta: meta } }))
  await act(async () => { await import("#web/spaces/refusal-card") })
  expect(container.querySelector('[data-testid="refusal-allow"]')?.textContent).toBe("Allow in Release")
})

test("the prompt's prefill shows over the composer, and its focus moves to the prompt as the answer starts", async () => {
  const { store, sockets } = setup()
  const { view } = chatTab(store)
  const { container } = render(store, view)
  await settle()
  const turn = sockets[0]!
  act(() => turn.open())
  const bar = () => container.querySelector<HTMLElement>('[data-testid="incognito-prefill"] [data-testid="prefill-bar"]')
  expect(bar()).toBeNull()

  act(() => turn.say({ type: "event", notification: { sessionId: "incognito", runId: null, event: { type: "prompt_progress", processed: 1_000, total: 4_000, cache: 500 } } }))
  expect(bar()?.getAttribute("aria-valuetext")).toBe(prefillText({ processed: 1_000, total: 4_000, cache: 500 }))
  act(() => bar()!.focus())
  act(() => turn.say({ type: "text", text: ANSWER }))

  expect(bar()).toBeNull()
  expect(document.activeElement === container.querySelector('[data-testid="incognito-prompt"]')).toBe(true)
})

test("Enter sends a follow-up once, only after the current turn ends", async () => {
  const { store, sockets } = setup()
  const { view } = chatTab(store)
  const { container } = render(store, view)
  await settle()
  const turn = sockets[0]!
  act(() => turn.open())
  const field = container.querySelector<HTMLTextAreaElement>(`[aria-label="${FOLLOW_UP}"]`)!
  const enter = (options: KeyboardEventInit = {}) => field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...options }))

  write(field, FOLLOW_UP_TEXT)
  act(() => { enter() })
  expect(field.value).toBe(FOLLOW_UP_TEXT)
  expect(button(container, STOP)).toBeDefined()
  act(() => turn.say({ type: "done", answer: ANSWER }))
  for (const options of [{ shiftKey: true }, { isComposing: true }]) {
    act(() => { expect(enter(options)).toBe(true) })
  }
  expect(field.value).toBe(FOLLOW_UP_TEXT)
  act(() => {
    enter()
    enter()
  })
  await settle()
  expect(field.value).toBe("")
  expect(sockets).toHaveLength(2)
  expect(button(container, STOP)).toBeDefined()
})

test("stopping ends the turn, and closing discards the chat with its tab", async () => {
  const { store } = setup()
  const { id, tab, view } = chatTab(store)
  const { container } = render(store, view)
  await settle()

  act(() => button(container, STOP)!.click())
  expect(store.getState().incognito.getState()[id]!.running).toBe(false)
  act(() => button(container, CLOSE_INCOGNITO)!.click())

  expect(store.getState().incognito.getState()[id]).toBeUndefined()
  expect(store.getState().center.tabs[tabId(tab)]).toBeUndefined()
})
