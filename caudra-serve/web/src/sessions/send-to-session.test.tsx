import { afterEach, expect, jest, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type MouseEvent as ReactMouseEvent } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ChatPlacement } from "@/center/model"
import { worktreeFileMention } from "@/composer/draft"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { PLACE_SEPARATOR, type Project, type ProjectSession } from "@/projects/api"
import type { SessionMatch } from "@/sessions/api"
import { GROUP_LABELS, NEW_SESSION, OPEN_NOW, SAME_WORKTREE, SEARCH_SESSIONS, SEARCHING, type Build } from "@/sessions/send-to"
import type { LinkedNode } from "@/nodes/api"
import { nodeIdSchema } from "@/lib/node"
import { sourceKey, type Source } from "@/sessions/source"
import { CANARY, CLIENT, RELEASE, TEST_SPACES } from "@/test/spaces"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"
import { appRouter } from "#web/router"
import { cutAfter } from "#web/test/spaces"
import { toastsFromNow } from "#web/test/toasts"
import { SEARCH_DELAY_MS } from "@/sessions/use-candidates"
import { ADD_TO_SESSION, CHOOSE_PROJECT, CHOOSE_SESSION, NEW_SESSION_PROJECT, SendToSession } from "./send-to-session"
import { addedText, OPEN_CHAT, useSendTo, type SendToOptions } from "./use-send-to"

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
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _placement?: ChatPlacement): Promise<string | null> => STARTED)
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
const starter = () => [...document.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent?.startsWith(NEW_SESSION))!
const projectChoice = () => document.querySelector<HTMLSelectElement>(`select[aria-label="${NEW_SESSION_PROJECT}"]`)!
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

  const add = button(`Add to ${OPEN.title}`)
  expect(add.title).toContain(OPEN.title)
  expect(add.getAttribute("aria-description")).toContain(APP.name)
  await act(async () => add.click())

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
  const asked: boolean[] = []
  const findSessions = async (_node: NodeId, _words: string, archived: boolean) => {
    asked.push(archived)
    return { matches: archived ? [PUT_AWAY] : [OLDER, { ...OLDER, id: OPEN.id }], indexing: false }
  }
  await mount(FILE, fileBuild, { findSessions })
  await openPicker()

  await type("login")
  expect(rows()).toEqual([OPEN.id, ELSEWHERE.id])
  expect(document.querySelector('[role="status"]')?.textContent).toBe(SEARCHING)
  await act(async () => jest.advanceTimersByTime(SEARCH_DELAY_MS))
  await act(async () => {})

  expect(asked.toSorted()).toEqual([false, true])
  expect(rows()).toEqual([OPEN.id, ELSEWHERE.id, OLDER.id, PUT_AWAY.id])
  expect(groupLabels()).toEqual([GROUP_LABELS.suggested, GROUP_LABELS.finished, GROUP_LABELS.older, GROUP_LABELS.archived])
  expect(document.querySelector('[role="status"]')).toBeNull()
})

const projectNames = () => [...projectChoice().options].map(({ textContent }) => textContent)

async function chooseProject(name: string) {
  const project = projectChoice()
  await act(async () => {
    project.value = [...project.options].find(({ textContent }) => textContent === name)!.value
    project.dispatchEvent(new Event("change", { bubbles: true }))
  })
}

test("Ctrl+Enter starts a session in the project picked for a source with none, the last one used first", async () => {
  const { store, newSession } = await mount(APP_SOURCE, () => ({ context: RUN_LOG }), { lastProject: { node: SELF_NODE, root: SECOND_ROOT } })
  await openPicker()
  expect(projectChoice().selectedOptions[0]?.textContent).toBe(SECOND.name)

  await chooseProject(APP.name)
  await press("Enter", { ctrlKey: true })

  expect(newSession.mock.calls).toEqual([[ROOT, undefined, SELF_NODE, "tab"]])
  expect(store.getState().drafts[STARTED]?.attachments.map((attachment) => attachment.name)).toEqual([RUN_LOG.label])
  expect(store.getState().lastProject).toEqual({ node: SELF_NODE, root: ROOT })
})

const IN_SPACES = { spaces: TEST_SPACES, projectTree: [{ ...APP, spaces: [CLIENT] }, { ...SECOND, spaces: [RELEASE] }], lastProject: { node: SELF_NODE, root: SECOND_ROOT } }

test("a new session starts in a project of the picked space, and its button names the space it opens in", async () => {
  const { newSession } = await mount(APP_SOURCE, () => ({ context: RUN_LOG }), { ...IN_SPACES, space: CLIENT })
  await openPicker()

  expect([starter().textContent, projectChoice().selectedOptions[0]?.textContent]).toEqual([`${NEW_SESSION} in Client`, APP.name])
  await chooseProject(SECOND.name)
  expect(starter().textContent).toBe(`${NEW_SESSION} in Release`)
  await act(async () => starter().click())
  expect(newSession.mock.calls).toEqual([[SECOND_ROOT, undefined, SELF_NODE, "tab"]])
})

test("in a picked space without a project a new session waits until one is chosen", async () => {
  await mount(APP_SOURCE, () => ({ context: RUN_LOG }), { ...IN_SPACES, space: CANARY })
  await openPicker()

  expect([starter().disabled, projectNames(), projectChoice().selectedIndex]).toEqual([true, [CHOOSE_PROJECT, APP.name, SECOND.name], 0])
  await chooseProject(APP.name)
  expect([starter().disabled, projectNames()]).toEqual([false, [APP.name, SECOND.name]])
})

test("without a project there is none to choose for a new session", async () => {
  await mount(APP_SOURCE, () => ({ context: RUN_LOG }), { projectTree: [] })
  await openPicker()

  expect([starter().disabled, projectNames()]).toEqual([true, []])
})

test("the button of a source with a project says the space and the project of its new session in full", async () => {
  await mount(FILE, fileBuild, IN_SPACES)
  await openPicker()

  expect(starter().textContent).toBe(`${NEW_SESSION} in Client${PLACE_SEPARATOR}${APP.name}`)
  expect(starter().querySelectorAll(".truncate")).toHaveLength(0)
})

test("a row names its space first, so why it suits the source never cuts the name off", async () => {
  const sessions = APP.sessions.map((session) => ({ ...session, space: CLIENT }))
  await mount(FILE, fileBuild, { ...IN_SPACES, projectTree: [{ ...APP, spaces: [CLIENT], sessions }] })
  await openPicker()

  expect(cutAfter("Client")).toEqual([[OPEN_NOW, SAME_WORKTREE, APP.name], [SAME_WORKTREE, APP.name]].map((parts) => parts.join(PLACE_SEPARATOR)))
})

const LAB = nodeIdSchema.parse("node_38phrs88j1p40fz73ewyzqpehv")
const LAB_MACHINE = { id: LAB, kind: "remote", label: "Lab", online: true, revoked_at: null, instances: [{ instance: "lab-1" }], sessions: { total: 1, offline: 0 } } as unknown as LinkedNode
const REMOTE: SessionMatch = { id: "remote", title: "Bench the parser", cwd: ROOT, time: "", snippet: [] }

async function searchFor(words: string) {
  await type(words)
  await act(async () => jest.advanceTimersByTime(SEARCH_DELAY_MS))
  await act(async () => {})
}

test("a session that matches only by what was said in it lists, from a linked machine too", async () => {
  jest.useFakeTimers()
  const asked: string[] = []
  const findSessions = async (node: NodeId, _words: string, archived: boolean) => {
    asked.push(node)
    const placed = (match: SessionMatch): SessionMatch => (node === SELF_NODE ? match : { ...match, node })
    return { matches: archived ? [] : node === SELF_NODE ? [placed({ ...OLDER, id: OTHER.id, title: OTHER.title })] : [placed(REMOTE)], indexing: false }
  }
  await mount(FILE, fileBuild, { findSessions, nodeListing: { kind: "listed", nodes: [LAB_MACHINE] } })
  await openPicker()

  await searchFor("tokenizer")

  expect(asked.toSorted()).toEqual([LAB, LAB, SELF_NODE, SELF_NODE])
  expect(rows()).toEqual([OTHER.id, REMOTE.id])
  expect(groupLabels()).toEqual([GROUP_LABELS.suggested, GROUP_LABELS.older])
})

test("a session picked from a search stays the one the source adds to", async () => {
  jest.useFakeTimers()
  const findSessions = async (_node: NodeId, _words: string, archived: boolean) => ({ matches: archived ? [] : [OLDER], indexing: false })
  const { store } = await mount(FILE, fileBuild, { findSessions })
  await openPicker()
  await searchFor("old")

  await act(async () => document.querySelector<HTMLElement>(`[data-session-id="${OLDER.id}"]`)!.click())

  expect(store.getState().drafts[OLDER.id]?.attachments).toHaveLength(1)
  expect(store.getState().targetSessions[OLDER.id]).toEqual({ id: OLDER.id, title: OLDER.title, node: SELF_NODE, cwd: ROOT })
  expect(button(`Add to ${OLDER.title}`)).toBeDefined()
})

test("Enter while a search runs and nothing matches yet starts no session", async () => {
  jest.useFakeTimers()
  const { newSession } = await mount(APP_SOURCE, () => ({ context: RUN_LOG }), { findSessions: () => new Promise(() => undefined) })
  await openPicker()

  await type("nothing like it")
  await press("Enter")

  expect(rows()).toEqual([])
  expect(newSession).not.toHaveBeenCalled()
  expect(search()).not.toBeNull()
})

test("without a session that suits the file, the button names none and opens the picker", async () => {
  await mount(FILE, fileBuild, { projectTree: [SECOND] })

  await act(async () => button(ADD_TO_SESSION).click())

  expect(search()).not.toBeNull()
  expect(rows()).toEqual([ELSEWHERE.id])
})

test("the picker gives the focus back to the chevron as it closes, which also closes it", async () => {
  await mount(FILE, fileBuild)
  await openPicker()

  await press("Escape")
  // Radix gives the focus back in a task of its own once the picker leaves.
  await act(() => new Promise((resolve) => setTimeout(resolve)))
  expect(search()).toBeNull()
  expect(document.activeElement).toBe(button(CHOOSE_SESSION))
  await openPicker()
  await openPicker()
  expect(search()).toBeNull()
})

test("a source that stays in front starts a new session behind the page, with Open chat on the toast", async () => {
  const { store, newSession, open } = await mount(FILE, fileBuild, {}, STAYS)
  const toasts = toastsFromNow()
  await openPicker()

  await press("Enter", { ctrlKey: true })

  expect(newSession.mock.calls).toEqual([[ROOT, undefined, SELF_NODE, "background"]])
  expect(store.getState().drafts[STARTED]?.attachments).toHaveLength(1)
  expect(open).not.toHaveBeenCalled()
  const actions = toasts().flatMap((entry) => ("action" in entry && entry.action && typeof entry.action === "object" && "label" in entry.action ? [entry.action.label] : []))
  expect(actions).toEqual([OPEN_CHAT])
})
