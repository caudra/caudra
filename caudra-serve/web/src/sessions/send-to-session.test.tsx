import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type MouseEvent as ReactMouseEvent } from "react"
import { createRoot, type Root } from "react-dom/client"

import { worktreeFileMention } from "@/composer/draft"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Project, ProjectSession } from "@/projects/api"
import type { SessionMatch } from "@/sessions/api"
import { GROUP_LABELS, type Build } from "@/sessions/send-to"
import { sourceKey, type Source } from "@/sessions/source"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"
import { appRouter } from "#web/router"
import { toastsFromNow } from "#web/test/toasts"
import { CHOOSE_SESSION, NEW_SESSION_PROJECT, SEARCH_SESSIONS, SEARCHING, SendToSession } from "./send-to-session"
import { addedText, OPEN_CHAT, SEARCH_DELAY_MS, useSendTo, type SendToOptions } from "./use-send-to"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

const ROOT = "/work/app"
const SECOND_ROOT = "/work/second"
const PATH = "src/main.rs"
const OUTSIDE = "The file is outside this session's folder."
const STARTED = "started"
const OPEN: ProjectSession = { id: "open", title: "Fix the login form", cwd: ROOT, updated_at: 3 }
const OTHER: ProjectSession = { id: "other", title: "Try the redesign", cwd: ROOT, updated_at: 2 }
const ELSEWHERE: ProjectSession = { id: "elsewhere", title: "Write the login docs", cwd: SECOND_ROOT, updated_at: 1 }
const APP: Project = { id: "app", root: ROOT, name: "app", worktrees: null, sessions: [OPEN, OTHER] }
const SECOND: Project = { id: "second", root: SECOND_ROOT, name: "second", worktrees: null, sessions: [ELSEWHERE] }
const FILE: Source = { kind: "file", node: SELF_NODE, root: ROOT, path: PATH }
const APP_SOURCE: Source = { kind: "app", app: "tracker" }
const OLDER: SessionMatch = { id: "older", title: "Old login work", cwd: ROOT, time: "", snippet: [] }
const PUT_AWAY: SessionMatch = { id: "put-away", title: "Archived login work", cwd: ROOT, time: "", snippet: [] }
const RUN_LOG = { label: "Run log", text: "Done" }

const mounted: Root[] = []
afterEach(() => {
  jest.useRealTimers()
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const fileBuild: Build = (target) => {
  const mention = worktreeFileMention(target.cwd, ROOT, PATH)
  return mention === null ? { refused: OUTSIDE } : { attachments: [mention] }
}

const SHOWS: SendToOptions = {}
const STAYS: SendToOptions = { stay: true }

function Harness({ source, build, options }: { source: Source; build: Build; options: SendToOptions }) {
  return <SendToSession sendTo={useSendTo(source, undefined, options)} build={build} />
}

async function mount(source: Source, build: Build, setup: Partial<AppState> = {}, options = SHOWS) {
  const store: AppStore = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const open = mock((_session: unknown, _placement?: unknown) => undefined)
  const focusCenterTab = mock((_id: string) => undefined)
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _instance?: string): Promise<string | null> => STARTED)
  store.setState({ projectTree: [APP, SECOND], open, focusCenterTab, newSession, ...setup } as Partial<AppState>)
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${OPEN.id}`] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <Harness source={source} build={build} options={options} />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { store, open, focusCenterTab, newSession }
}

const button = (name: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent === name || node.getAttribute("aria-label") === name)!
const search = () => document.querySelector<HTMLInputElement>(`input[aria-label="${SEARCH_SESSIONS}"]`)!
const rows = () => [...document.querySelectorAll<HTMLElement>('[role="option"][data-session-id]')].map((row) => row.dataset.sessionId)
const groupLabels = () => [...document.querySelectorAll('[role="listbox"] [role="group"]')].map((group) => document.getElementById(group.getAttribute("aria-labelledby")!)!.textContent)

async function openPicker() {
  await act(async () => button(CHOOSE_SESSION).click())
}

async function press(key: string, init: KeyboardEventInit = {}) {
  await act(async () => search().dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key, ...init })))
}

async function type(text: string) {
  const input = search()
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

test("Add to its title adds to the open session in one click, shows its chat and says where it went", async () => {
  const { store, open, focusCenterTab } = await mount(FILE, fileBuild)
  const toasts = toastsFromNow()

  await act(async () => button(`Add to ${OPEN.title}`).click())

  expect(store.getState().drafts[OPEN.id]?.attachments.map((attachment) => attachment.name)).toEqual([PATH])
  expect(open.mock.calls).toEqual([[{ id: OPEN.id, title: OPEN.title, cwd: ROOT, node: SELF_NODE }, "tab"]])
  expect(focusCenterTab).toHaveBeenCalledTimes(1)
  expect(toasts().map((entry) => "title" in entry && entry.title)).toEqual([addedText(PATH, OPEN.title)])
  expect(store.getState().sendTargets[sourceKey(FILE)]).toBe(OPEN.id)
})

test.each([
  ["any other source shows the session's chat at once", SHOWS, 1, []],
  ["a source that stays in front, as a browser tab does, offers Open chat on the toast", STAYS, 0, [OPEN_CHAT]],
] as const)("%s", async (_, options, shownAtOnce, actions) => {
  const { store, open } = await mount(FILE, fileBuild, {}, options)
  const toasts = toastsFromNow()

  await act(async () => button(`Add to ${OPEN.title}`).click())

  expect(store.getState().drafts[OPEN.id]?.attachments).toHaveLength(1)
  expect(open).toHaveBeenCalledTimes(shownAtOnce)
  const action = toasts().flatMap((entry) => ("action" in entry && entry.action && typeof entry.action === "object" && "label" in entry.action ? [entry.action] : []))
  expect(action.map((entry) => entry.label)).toEqual([...actions])
  await act(async () => action[0]?.onClick({ currentTarget: document.createElement("button") } as unknown as ReactMouseEvent<HTMLButtonElement>))
  expect(open).toHaveBeenCalledTimes(1)
})

test("the chevron opens the picker in its search field, by group, and the arrow keys and Enter pick", async () => {
  const { store } = await mount(FILE, fileBuild, { statuses: { [ELSEWHERE.id]: { session: ELSEWHERE.id, state: { blocked: "permission" }, holder: "server", subagents: [], more: 0 } } } as Partial<AppState>)

  await openPicker()

  expect(document.activeElement).toBe(search())
  expect(rows()).toEqual([OPEN.id, OTHER.id, ELSEWHERE.id])
  expect(groupLabels()).toEqual([GROUP_LABELS.suggested, GROUP_LABELS.needs])
  await press("ArrowDown")
  await press("Enter")
  expect(store.getState().drafts[OTHER.id]?.attachments).toHaveLength(1)
  expect(search()).toBeNull()
  expect(store.getState().sendTargets[sourceKey(FILE)]).toBe(OTHER.id)
})

test("a session that cannot take the file says why and shows nothing", async () => {
  const { store, open } = await mount(FILE, fileBuild)
  const toasts = toastsFromNow()
  await openPicker()

  await act(async () => document.querySelector<HTMLElement>(`[data-session-id="${ELSEWHERE.id}"]`)!.click())

  expect(toasts().map((entry) => "title" in entry && entry.title)).toEqual([OUTSIDE])
  expect(open).not.toHaveBeenCalled()
  expect(store.getState().drafts[ELSEWHERE.id]).toBeUndefined()
})

test("typing filters the sessions and adds what the server finds, older and archived, once each", async () => {
  jest.useFakeTimers()
  const asked: string[] = []
  spyOn(globalThis, "fetch").mockImplementation((async (input: string | URL | Request) => {
    const url = new URL(String(input), "http://caudra.test")
    asked.push(url.searchParams.get("archived") ?? "false")
    const matches = url.searchParams.get("archived") === "true" ? [PUT_AWAY] : [OLDER, { ...OLDER, id: OPEN.id }]
    return Response.json({ matches, indexing: false })
  }) as unknown as typeof globalThis.fetch)
  await mount(FILE, fileBuild)
  await openPicker()

  await type("login")
  expect(rows()).toEqual([OPEN.id, ELSEWHERE.id])
  expect(document.querySelector('[role="status"]')?.textContent).toBe(SEARCHING)
  await act(async () => jest.advanceTimersByTime(SEARCH_DELAY_MS))
  await act(async () => {})

  expect(asked.toSorted()).toEqual(["false", "true"])
  expect(rows()).toEqual([OPEN.id, ELSEWHERE.id, OLDER.id, PUT_AWAY.id])
  expect(groupLabels()).toEqual([GROUP_LABELS.suggested, GROUP_LABELS.finished, GROUP_LABELS.older, GROUP_LABELS.archived])
  expect(document.querySelector('[role="status"]')).toBeNull()
})

test("Ctrl+Enter starts a session in the project picked for a source with none, the last one used first", async () => {
  const { store, newSession } = await mount(APP_SOURCE, () => ({ context: RUN_LOG }), { lastProject: { node: SELF_NODE, root: SECOND_ROOT } })
  await openPicker()
  const project = document.querySelector<HTMLSelectElement>(`select[aria-label="${NEW_SESSION_PROJECT}"]`)!
  expect(project.selectedOptions[0]?.textContent).toBe(SECOND.name)

  await act(async () => {
    project.value = project.options[0]!.value
    project.dispatchEvent(new Event("change", { bubbles: true }))
  })
  await press("Enter", { ctrlKey: true })

  expect(newSession.mock.calls).toEqual([[ROOT, undefined, SELF_NODE, undefined]])
  expect(store.getState().drafts[STARTED]?.attachments.map((attachment) => attachment.name)).toEqual([RUN_LOG.label])
  expect(store.getState().lastProject).toEqual({ node: SELF_NODE, root: ROOT })
})
