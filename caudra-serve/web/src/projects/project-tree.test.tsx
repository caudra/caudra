import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { StartMode } from "@/acp/wire"
import { chatTab, DEFAULT_LAYOUT, tabId, type ChatPlacement } from "@/center/model"
import { emptySession, reduce } from "@/chat/reducer"
import { SidebarProvider } from "#web/components/ui/sidebar"
import type { SessionStatus } from "@/events/stream"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { baseName } from "@/lib/paths"
import {
  foldersPath,
  NO_PROJECTS,
  projectPath,
  projectsPath,
  projectGroup,
  projectWorktreesPath,
  worktreeGroup,
  worktreePath,
  type Project,
  type Worktree,
  type WorktreeOrigin,
} from "@/projects/api"
import { CONNECTION, DESCRIPTOR } from "#web/integrations/testing"
import { PUBLISH_TO } from "#web/integrations/repositories/publish"
import { COPY_PATH, DETACHED, OPEN_BOARD, PRIMARY, ProjectTree, SHOW_CHECKOUT_TABS, SHOW_PROJECT_TABS, WORKTREES } from "#web/projects/project-tree"
import { MADE_BY } from "@/projects/forest"
import { ATTENTION_LABELS } from "@/sessions/organization"
import { removalPreview, REMOVAL_EFFECT, SESSIONS_TO_ARCHIVE, TABS_TO_CLOSE, TERMINALS_TO_CLOSE, WORKING, WORKING_REFUSES, WORKTREE_REMOVAL_EFFECT, type RemovalState } from "#web/projects/remove-project"
import { appRouter, type AppRouter } from "#web/router"
import type { ListedSession } from "@/sessions/api"
import type { SpaceId } from "@/spaces/api"
import { OVERVIEW } from "#web/spaces/space-pages"
import { shellsLabel, subagentsLabel } from "#web/status/session-status"
import { createAppStore, OFFLINE, StoreContext, terminalTab, type AppStore } from "@/store"
import { CLIENT, RELEASE } from "@/test/spaces"

const PROJECTS_PATH = projectsPath()

const MAIN = "/work/app"
const LINKED = "/work/app.worktrees/login"
const NOTES = "/work/notes ü"
const BRANCH = "feature/login"
const CREATED = "/work/app.worktrees/signup"
const NEW_BRANCH = "feature/signup"
const DIRTY = "worktree feature/login has uncommitted changes: notes.txt. Commit, stash or discard them first"
const HELD = "worktree feature/login has a session open: \"Fix the login\" (s1). Let the turns finish, or close the sessions, first"
const STOPPING = "the server is stopping, so no worktree was created or removed. Try again once it has restarted"
const NOT_A_DIRECTORY = "/nowhere is not a directory: No such file or directory"
const CONFLICT = 409
const UNAVAILABLE = 503
const BAD_REQUEST = 400
const PROJECT_ROW = '[data-testid="project"]'
const WORKTREE_ROW = '[data-testid="worktree"]'
const ACTIVITY = '[data-testid="activity"]'
const SUBAGENTS = 3
const SHELLS = 2
const REFUSAL = '[data-testid="refusal"]'
const ALL_PROJECTS_ROW = '[data-testid="all-projects"]'
const HOME = "/"
const OPEN_SESSION = "s1"
const OTHER_SESSION = "s2"
const PANEL = "changes"
const MACHINE_GROUP = '[data-testid="machine-projects"]'
const MACHINE_LABEL = "build box"
const NODE = testNodeId("node")
const REMOTE_ROOT = "/srv/build"
const SEEN = Date.UTC(2026, 9, 30, 12)
const REMOTE_NODE: LinkedNode = {
  id: NODE,
  label: MACHINE_LABEL,
  kind: "remote",
  online: true,
  instances: [{ instance: "i-node", process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: SEEN, policy: {
    revision: 1,
    paused: false,
    allow_new_sessions: true,
    max_permission_mode: "auto",
    services: ["terminal", "workbench"],
    roots: [REMOTE_ROOT],
  } }],
  sessions: { total: 0, offline: 0 },
  scopes: [],
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}

const worktree = (id: string, root: string, branch: string | null, main: boolean): Worktree => ({
  id,
  root,
  branch,
  main,
  sessions: [],
})
const APP: Project = {
  id: "app",
  root: MAIN,
  name: "app",
  worktrees: [worktree("main", MAIN, "main", true), worktree("login", LINKED, BRANCH, false)],
  sessions: [],
}
const NOT_GIT: Project = { id: "notes", root: NOTES, name: "notes ü", worktrees: null, sessions: [] }
const UNSEEN = "/work/fresh"
const UNSEEN_PROJECT: Project = {
  id: "fresh",
  root: UNSEEN,
  name: "fresh",
  worktrees: [worktree("fresh-main", UNSEEN, "main", true)],
  sessions: [],
}
const APP_GROUP = projectGroup(APP)
const LINKED_GROUP = worktreeGroup(APP.worktrees![1]!)
const NO_SESSIONS = { sessions: [], nextCursor: null }
const WORK = "/work"
const ADD_PROJECT_BUTTON = '[data-testid="add-project"]'
const FOLDER_PICKER = '[data-testid="folder-picker"]'
const FOLDER_ROW = '[data-testid="folder-row"]'
const FOLDER_PICK = '[data-testid="folder-pick"]'
const FOLDER_ROW_ACTION = '[data-testid="folder-row-action"]'
const ADD_PROJECT_EMPTY = '[data-testid="add-project-empty"]'

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
  localStorage.clear()
})

interface Asked {
  path: string
  method: string
  body: unknown
}

type Answer = (asked: Asked) => Response | Promise<Response>

/** A store whose server answers each request with `answer`, and the requests
 * it was sent, the session lists aside. */
function projectsStore(answer: Answer) {
  const asked: Asked[] = []
  const store = createAppStore({
    fetch: (async (path: string, init?: RequestInit) => {
      const request = { path, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : null }
      asked.push(request)
      return answer(request)
    }) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _placement?: ChatPlacement, _mode?: StartMode, _space?: SpaceId | null): Promise<string | null> => null)
  const listSessions = mock(async (_cursor?: string) => NO_SESSIONS)
  store.setState({ listSessions, newSession })
  return {
    store,
    asked,
    newSession,
    changes: () => asked.filter((request) => request.method !== "GET"),
    listed: () => asked.filter((request) => request.path.endsWith("/sessions")).map((request) => request.path),
  }
}

/** Lists `projects` and no session under any row, and answers every change
 * with `change`. */
function listing(projects: Project[], change: Answer = () => new Response(null, { status: 204 })): Answer {
  return (asked) => {
    if (asked.method !== "GET") {
      return change(asked)
    }
    if (asked.path === PROJECTS_PATH) {
      return Response.json(projects)
    }
    const url = new URL(asked.path, "http://localhost")
    if (url.pathname === foldersPath()) {
      const path = url.searchParams.get("path") ?? WORK
      return Response.json({ path, parent: null, repository: false, folders: [{ name: baseName(NOTES), repository: false }], truncated: false, home: WORK, roots: null })
    }
    return Response.json(asked.path.endsWith("/sessions") ? NO_SESSIONS : [])
  }
}

const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

const routerAt = (path: string) => appRouter(createMemoryHistory({ initialEntries: [path] }))

function mount(store: AppStore, router: AppRouter = routerAt(HOME)): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <SidebarProvider>
            <nav className="project-nav"><ProjectTree /></nav>
          </SidebarProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return container
}

function click(container: HTMLElement, selector: string) {
  const element = container.querySelector(selector)
  expect(element).toBeInstanceOf(HTMLElement)
  act(() => (element as HTMLElement).click())
}

function type(container: HTMLElement, form: string, value: string) {
  const input = container.querySelector(`${form} input`) as HTMLInputElement
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!
  act(() => {
    setValue.call(input, value)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  act(() => (container.querySelector(form) as HTMLFormElement).requestSubmit())
}

const PROJECT_MENU = '[data-testid="project-actions"]'
const WORKTREE_MENU = '[data-testid="worktree-actions"]'

/** Opens the first ⋯ menu `menu` names within `within`. */
async function openMenu(within: ParentNode, menu: string) {
  const trigger = within.querySelector(menu)
  expect(trigger).toBeInstanceOf(HTMLElement)
  await act(async () => void trigger!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
}

/** Picks the item `item` names from the first ⋯ menu `menu` names within `within`. */
async function choose(within: ParentNode, menu: string, item: string) {
  await openMenu(within, menu)
  click(document.body, `[data-testid="${item}"]`)
}

const projectItem = (container: HTMLElement, id: string) => container.querySelector(`[data-project-id="${id}"]`)!.closest("li")!
const FOLD_PROJECT = '[data-testid="fold-project"]'
const PROJECT_BRANCH = '[data-testid="project-branch"]'
const WORKTREE_LIST = '[data-testid="worktrees"]'

function unfold(container: HTMLElement, id = APP.id) {
  act(() => projectItem(container, id).querySelector<HTMLElement>(FOLD_PROJECT)!.click())
}

async function shown(projects: Project[], change?: Answer, router?: AppRouter) {
  const store = projectsStore(listing(projects, change))
  await store.store.getState().refreshProjects()
  const container = mount(store.store, router)
  return { ...store, container }
}

async function unfolded(projects: Project[], change?: Answer, router?: AppRouter) {
  const page = await shown(projects, change, router)
  unfold(page.container)
  return page
}

test("a repository folds its checkouts under a count until unfolded, the primary first, and a directory outside git has no worktree section", async () => {
  const { container } = await shown([APP, NOT_GIT])
  const app = projectItem(container, APP.id)
  expect(app.querySelector(WORKTREE_LIST)).toBeNull()
  expect(app.querySelector('[data-testid="project-worktrees"]')?.textContent).toBe(`${APP.worktrees!.length} ${WORKTREES}`)

  unfold(container)
  const projects = [...container.querySelectorAll(PROJECT_ROW)].map((row) => row.getAttribute("title"))
  const worktrees = [...container.querySelectorAll(WORKTREE_ROW)].map((row) => row.textContent)
  const notGit = projectItem(container, NOT_GIT.id)

  expect(projects).toEqual([MAIN, NOTES])
  expect(app.querySelector('[data-testid="main-checkout"]')?.textContent).toBe(`main${PRIMARY}`)
  expect(worktrees).toEqual([BRANCH])
  expect(notGit.querySelector(WORKTREE_LIST)).toBeNull()
  expect(notGit.querySelector(FOLD_PROJECT)).toBeNull()
  expect(notGit.querySelector(PROJECT_BRANCH)).toBeNull()
  await openMenu(notGit, PROJECT_MENU)
  expect(menuItem(COPY_PATH)).toBeDefined()
  expect(document.querySelector('[data-testid="new-worktree"]')).toBeNull()
})

test("an empty list says there are no projects only once it arrives", async () => {
  const { store } = projectsStore(listing([]))
  const container = mount(store)
  expect(container.textContent).not.toContain(NO_PROJECTS)

  await act(() => store.getState().refreshProjects())

  expect(container.textContent).toContain(NO_PROJECTS)
})

test("picking a worktree lists the sessions in its directory, and its new chat opens there", async () => {
  const { store, container, newSession } = await unfolded([APP])

  click(container, `${WORKTREE_ROW} button[title="${LINKED}"]`)
  expect(store.getState().group).toEqual(LINKED_GROUP)
  click(container, `[data-testid="project-new-chat"]`)
  await settle()

  expect(store.getState().group).toEqual(APP_GROUP)
  expect(newSession.mock.calls).toEqual([[MAIN, undefined, SELF_NODE, undefined, undefined, null]])
})

test.each([
  ["a project", PROJECT_ROW, APP_GROUP],
  ["a worktree", `${WORKTREE_ROW} button[title="${LINKED}"]`, LINKED_GROUP],
  ["every project", ALL_PROJECTS_ROW, null],
])("picking %s leaves the open session, in the panel it showed", async (_, row, group) => {
  const router = routerAt(`/sessions/${OPEN_SESSION}?panel=${PANEL}`)
  const { store, container } = await unfolded([APP], undefined, router)
  if (group === null) act(() => store.getState().pickProject(APP_GROUP))

  click(container, row)
  await settle()

  expect(store.getState().group).toEqual(group)
  expect(router.state.location.pathname).toBe(HOME)
  expect(router.state.location.search).toEqual({ panel: PANEL })
  expect(router.history.length).toBe(2)
})

test("picking a row again shows the session its tabs focused, and a session opened outside the row picks the row of it shown last, else the innermost", async () => {
  const router = routerAt(HOME)
  const { store, container } = await unfolded([APP], undefined, router)
  const listed = (id: string, cwd: string): ListedSession => ({ id, cwd, title: null, name: id })
  act(() => store.setState({ known: { [OPEN_SESSION]: listed(OPEN_SESSION, LINKED), [OTHER_SESSION]: listed(OTHER_SESSION, MAIN) } }))

  click(container, `${WORKTREE_ROW} button[title="${LINKED}"]`)
  act(() => store.getState().placeChat(chatTab(OPEN_SESSION, SELF_NODE), "retarget"))
  click(container, ALL_PROJECTS_ROW)
  await settle()
  const everyProject = router.state.location.pathname
  click(container, `${WORKTREE_ROW} button[title="${LINKED}"]`)
  await settle()
  const restored = router.state.location.pathname
  act(() => store.getState().pickScopeOf(OTHER_SESSION))
  const innermost = store.getState().group
  act(() => store.getState().pickScopeOf(OPEN_SESSION))
  const shownLast = store.getState().group
  act(() => store.getState().pickProject(null))
  act(() => store.getState().pickScopeOf(OTHER_SESSION))

  expect([everyProject, restored]).toEqual([HOME, `/sessions/${OPEN_SESSION}`])
  expect([innermost, shownLast, store.getState().group]).toEqual([worktreeGroup(APP.worktrees![0]!), LINKED_GROUP, null])
})

test("picking a project with no session open stays where the page is", async () => {
  const router = routerAt(`${HOME}?panel=${PANEL}`)
  const { store, container } = await shown([APP], undefined, router)

  click(container, PROJECT_ROW)
  await settle()

  expect(store.getState().group).toEqual(APP_GROUP)
  expect(router.state.location.href).toBe(`${HOME}?panel=${PANEL}`)
  expect(router.history.length).toBe(1)
})

test("a project added from the folder browser is picked, and listed once the event stream tells it", async () => {
  const { store, container, changes } = await shown([], () => Response.json(NOT_GIT, { status: 201 }))

  click(container, ADD_PROJECT_BUTTON)
  await settle()
  click(document.body, FOLDER_ROW)
  await settle()
  click(document.body, FOLDER_PICK)
  await settle()
  act(() => store.getState().hearProjects(SELF_NODE, [NOT_GIT]))

  expect(changes()).toEqual([{ path: PROJECTS_PATH, method: "POST", body: { path: NOTES } }])
  expect(store.getState().group).toEqual(projectGroup(NOT_GIT))
  expect(document.querySelector(FOLDER_PICKER)).toBeNull()
  expect(container.querySelector(`[data-project-id="${NOT_GIT.id}"]`)).not.toBeNull()
})

test("a folder the server refuses to add keeps the browser open and says why there", async () => {
  const { container } = await shown([], () => new Response(`${NOT_A_DIRECTORY}\n`, { status: BAD_REQUEST }))

  click(container, ADD_PROJECT_BUTTON)
  await settle()
  type(document.body, `${FOLDER_PICKER} form`, "/nowhere")
  await settle()
  click(document.body, FOLDER_PICK)
  await settle()

  expect(document.querySelector(`${FOLDER_PICKER} [role="alert"]`)?.textContent).toBe(NOT_A_DIRECTORY)
  expect(container.querySelector(REFUSAL)).toBeNull()
})

test("with no projects, the sidebar offers Add project, which opens the folder browser", async () => {
  const { container } = await shown([])

  click(container, ADD_PROJECT_EMPTY)
  await settle()

  expect(document.querySelector(FOLDER_PICKER)).not.toBeNull()
})

test("a listed project opens from the folder browser without asking the server to add it", async () => {
  const { store, container, changes } = await shown([NOT_GIT])
  expect(container.querySelector(ADD_PROJECT_EMPTY)).toBeNull()

  click(container, ADD_PROJECT_BUTTON)
  await settle()
  expect(document.querySelector(FOLDER_ROW)?.hasAttribute("data-listed")).toBe(true)
  click(document.body, FOLDER_ROW_ACTION)
  await settle()

  expect(changes()).toEqual([])
  expect(store.getState().group).toEqual(projectGroup(NOT_GIT))
  expect(document.querySelector(FOLDER_PICKER)).toBeNull()
})

test("a new worktree is created on its branch, picked, and opens a chat there", async () => {
  const created = worktree("signup", CREATED, NEW_BRANCH, false)
  const { store, container, changes, newSession } = await shown([APP], () => Response.json(created, { status: 201 }))

  await choose(container, PROJECT_MENU, "new-worktree")
  type(container, '[data-testid="new-worktree-form"]', ` ${NEW_BRANCH} `)
  await settle()

  expect(changes()).toEqual([{ path: projectWorktreesPath(APP.id), method: "POST", body: { branch: NEW_BRANCH } }])
  expect(store.getState().group).toEqual(worktreeGroup(created))
  expect(newSession.mock.calls).toEqual([[CREATED, undefined, SELF_NODE, undefined, undefined, null]])
})

test("a new chat and a new worktree of a row ask for the space that is picked then, which stays picked", async () => {
  const created = Promise.withResolvers<Response>()
  const { store, container, newSession } = await shown([{ ...APP, spaces: [CLIENT, RELEASE] }], () => created.promise)
  const pick = (space: SpaceId) => act(() => store.getState().pickSpace(space))

  pick(RELEASE)
  click(container, `[data-testid="project-new-chat"]`)
  await settle()
  expect(store.getState().space).toBe(RELEASE)

  await choose(container, PROJECT_MENU, "new-worktree")
  type(container, '[data-testid="new-worktree-form"]', NEW_BRANCH)
  pick(CLIENT)
  created.resolve(Response.json(worktree("signup", CREATED, NEW_BRANCH, false), { status: 201 }))
  await settle()

  expect(newSession.mock.calls.map(([cwd, , , , , space]) => [cwd, space])).toEqual([[MAIN, RELEASE], [CREATED, RELEASE]])
})

const WORKTREE_DIALOG = '[data-testid="remove-worktree-dialog"]'
const CONFIRM_REMOVE = '[data-testid="confirm-remove"]'
const menuItem = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent === label)

function rightClick(element: Element) {
  act(() => {
    element.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 }))
  })
}

test("removing a worktree asks in a dialog first, and Cancel removes nothing", async () => {
  const { container, changes } = await unfolded([APP])

  await choose(container, WORKTREE_MENU, "remove-worktree")
  const asked = document.body.querySelector(WORKTREE_DIALOG)!
  expect(asked.textContent).toContain(`Remove ${BRANCH}?`)
  expect(asked.textContent).toContain(WORKTREE_REMOVAL_EFFECT)
  act(() => [...asked.querySelectorAll<HTMLElement>("button")].find((button) => button.textContent === "Cancel")!.click())

  expect(document.body.querySelector(WORKTREE_DIALOG)).toBeNull()
  expect(changes()).toEqual([])
})

test.each([
  ["a project", PROJECT_ROW, ["New session", "New worktree…", OPEN_BOARD, "Copy path", "Remove…"]],
  ["a worktree", `${WORKTREE_ROW} button`, ["New session", OPEN_BOARD, "Copy path", "Remove…"]],
])("a right click on %s row lists its commands", async (_, row, labels) => {
  const { container } = await unfolded([APP])

  rightClick(container.querySelector(row)!)

  expect([...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent)).toEqual(labels)
})

test.each([
  ["a project", PROJECT_MENU, ["New worktree…", OPEN_BOARD, COPY_PATH, "Remove…"]],
  ["a worktree", WORKTREE_MENU, [OPEN_BOARD, COPY_PATH, "Remove…"]],
])("the ⋯ menu of %s row lists its commands but the new session its row shows", async (_, menu, labels) => {
  const { container } = await unfolded([APP])

  await openMenu(container, menu)

  expect([...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent)).toEqual(labels)
})

test("a project's ⋯ menu publishes its main checkout to a connected service", async () => {
  const { store, container } = await shown([APP])
  await settle()
  act(() => store.setState({ integrations: { connections: [CONNECTION], integrations: [{ ...DESCRIPTOR, capabilities: { ...DESCRIPTOR.capabilities, repositories: true } }] } }))
  const publish = `${PUBLISH_TO} ${DESCRIPTOR.name}`

  await openMenu(container, PROJECT_MENU)
  act(() => menuItem(`${publish}…`)!.click())
  await settle()

  expect(document.querySelector('[role="dialog"]')?.textContent).toContain(publish)
})

test.each([
  ["a project row opens the board of its main checkout", PROJECT_ROW, APP.worktrees![0]!.id],
  ["a worktree row opens its own board", `${WORKTREE_ROW} button`, APP.worktrees![1]!.id],
])("%s", async (_, row, worktree) => {
  const { container, store } = await unfolded([APP])

  rightClick(container.querySelector(row)!)
  act(() => menuItem(OPEN_BOARD)!.click())

  const board = tabId({ kind: "board", node: SELF_NODE, worktree })
  expect(store.getState().center.tabs[board]).toBeDefined()
  expect(Object.values(store.getState().center.groups).some((group) => group.active === board)).toBe(true)
})

test("a worktree row's menu asks before removing it, as its button does", async () => {
  const { container, changes } = await unfolded([APP])

  rightClick(container.querySelector(`${WORKTREE_ROW} button`)!)
  act(() => menuItem("Remove…")!.click())
  act(() => document.body.querySelector<HTMLElement>(CONFIRM_REMOVE)!.click())
  await settle()

  expect(changes()).toEqual([{ path: worktreePath("login"), method: "DELETE", body: null }])
})

test("a folded project's menu opens the new worktree form without revealing its checkouts", async () => {
  const { container } = await shown([APP])

  rightClick(container.querySelector(PROJECT_ROW)!)
  act(() => menuItem("New worktree…")!.click())

  expect(container.querySelector('[data-testid="new-worktree-form"]')).not.toBeNull()
  expect(container.querySelector(WORKTREE_ROW)).toBeNull()
  expect(container.querySelector(FOLD_PROJECT)?.getAttribute("aria-expanded")).toBe("false")
})

test("removing the picked worktree picks every project again", async () => {
  const { store, container, changes } = await shown([APP])
  act(() => store.getState().pickProject(LINKED_GROUP))

  await choose(container, WORKTREE_MENU, "remove-worktree")
  click(document.body, CONFIRM_REMOVE)
  await settle()

  expect(changes()).toEqual([{ path: worktreePath("login"), method: "DELETE", body: null }])
  expect(store.getState().group).toBeNull()
  expect(container.querySelector(REFUSAL)).toBeNull()
})

test.each([
  ["dirty files", CONFLICT, DIRTY],
  ["a held session", CONFLICT, HELD],
  ["a stopping server", UNAVAILABLE, STOPPING],
])("a removal refused for %s shows the refusal by name until dismissed", async (_, status, refusal) => {
  const { store, container } = await shown([APP], () => new Response(`${refusal}\n`, { status }))
  act(() => store.getState().pickProject(LINKED_GROUP))

  await choose(container, WORKTREE_MENU, "remove-worktree")
  click(document.body, CONFIRM_REMOVE)
  await settle()

  expect(container.querySelector(`${WORKTREE_ROW} ${REFUSAL}`)?.textContent).toBe(refusal)
  expect(store.getState().refusals).toEqual({ login: refusal })
  expect(store.getState().group).toEqual(LINKED_GROUP)
  click(container, `${REFUSAL} button`)
  expect(container.querySelector(REFUSAL)).toBeNull()
})

const APP_SESSION = { id: OPEN_SESSION, title: "Fix the login", cwd: LINKED, updated_at: 1 }
const ARCHIVED_SESSION = { id: "s-archived", title: "Old", cwd: MAIN, updated_at: 1 }
const APP_WITH_SESSIONS: Project = {
  ...APP,
  worktrees: [{ ...APP.worktrees![0]!, sessions: [ARCHIVED_SESSION] }, { ...APP.worktrees![1]!, sessions: [APP_SESSION] }],
}
const LINKED_FILE = { kind: "file", node: SELF_NODE, worktree: "login", path: "src/login.ts" } as const
const DIALOG = '[data-testid="remove-project-dialog"]'

/** Lists `APP_WITH_SESSIONS` and `NOT_GIT` until a removal succeeds, then `NOT_GIT` alone. */
async function removable(refusal?: Response, router?: AppRouter) {
  let removed = false
  const answer: Answer = (asked) => {
    if (asked.method === "DELETE") {
      if (refusal) return refusal
      removed = true
      return new Response(null, { status: 204 })
    }
    return listing(removed ? [NOT_GIT] : [APP_WITH_SESSIONS, NOT_GIT])(asked)
  }
  const store = projectsStore(answer)
  await store.store.getState().refreshProjects()
  store.store.setState({ known: { [ARCHIVED_SESSION.id]: { id: ARCHIVED_SESSION.id, cwd: MAIN, title: "Old", name: "Old", archivedAt: 1 } } })
  return { ...store, container: mount(store.store, router) }
}

function dialog(): HTMLElement | null {
  return document.body.querySelector(DIALOG)
}

test("removing a project asks first, listing what it archives and closes, and Cancel removes nothing", async () => {
  const { store, container, changes } = await removable()
  act(() => {
    store.getState().openCenterTab(LINKED_FILE)
    store.getState().hearTerminals(SELF_NODE, [{ id: 3, cwd: `${LINKED}/src`, command: null, exited: false }])
    store.setState({ statuses: { [OPEN_SESSION]: { session: OPEN_SESSION, state: "working", subagents: [], more: 0, holder: { kind: "self" } } as unknown as SessionStatus } })
  })

  await choose(projectItem(container, APP.id), PROJECT_MENU, "remove-project")
  const groups = [...dialog()!.querySelectorAll('[data-testid="removal-group"]')].map((group) => group.textContent)

  expect(groups).toEqual([
    `${SESSIONS_TO_ARCHIVE} (1)${APP_SESSION.title}${WORKING}`,
    `${TERMINALS_TO_CLOSE} (1)src`,
    `${TABS_TO_CLOSE} (1)login.ts`,
  ])
  expect(dialog()!.textContent).toContain(REMOVAL_EFFECT)
  expect(dialog()!.textContent).toContain(WORKING_REFUSES)
  act(() => [...dialog()!.querySelectorAll("button")].find((button) => button.textContent === "Cancel")!.click())

  expect(dialog()).toBeNull()
  expect(changes()).toEqual([])
})

test("removing the project of the picked worktree and the open session leaves both and closes its tabs", async () => {
  const router = routerAt(`/sessions/${OPEN_SESSION}?panel=${PANEL}`)
  await router.load()
  const { store, container, changes } = await removable(undefined, router)
  act(() => {
    store.getState().pickProject(LINKED_GROUP)
    store.getState().openCenterTab(LINKED_FILE)
    store.setState({ known: { ...store.getState().known, [OPEN_SESSION]: { id: OPEN_SESSION, cwd: LINKED, title: null, name: APP_SESSION.title } } })
  })

  await choose(projectItem(container, APP.id), PROJECT_MENU, "remove-project")
  act(() => (dialog()!.querySelector('[data-testid="confirm-remove-project"]') as HTMLElement).click())
  await settle()

  expect(changes()).toEqual([{ path: projectPath(APP.id), method: "DELETE", body: null }])
  expect(store.getState().group).toBeNull()
  expect(Object.values(store.getState().center.tabs)).not.toContainEqual(LINKED_FILE)
  expect(router.state.location.pathname).toBe(HOME)
  expect([...container.querySelectorAll(PROJECT_ROW)].map((row) => row.getAttribute("title"))).toEqual([NOTES])
})

test("a refused project removal keeps the project and shows why on its row", async () => {
  const { store, container } = await removable(new Response(`${HELD}\n`, { status: CONFLICT }))

  await choose(projectItem(container, APP.id), PROJECT_MENU, "remove-project")
  act(() => (dialog()!.querySelector('[data-testid="confirm-remove-project"]') as HTMLElement).click())
  await settle()

  expect(store.getState().refusals).toEqual({ [APP.id]: HELD })
  expect(container.querySelector(`[data-project-id="${APP.id}"]`)?.closest("li")?.querySelector(REFUSAL)?.textContent).toBe(HELD)
})

const jumps = (within: ParentNode) => [...within.querySelectorAll<HTMLElement>('[data-testid="jump"]')]
const jumpTo = (within: ParentNode, name: string) => act(() => jumps(within).find((link) => link.textContent === name)!.click())

test("the removal dialog links what it names, and a link closes it and shows that", async () => {
  const router = routerAt(HOME)
  await router.load()
  const { store, container } = await removable(undefined, router)
  act(() => store.getState().hearTerminals(SELF_NODE, [{ id: 3, cwd: `${LINKED}/src`, command: null, exited: false }]))

  await choose(projectItem(container, APP.id), PROJECT_MENU, "remove-project")
  expect(jumps(dialog()!).map((link) => link.textContent)).toEqual([APP_SESSION.title, "src"])
  jumpTo(dialog()!, "src")
  const { center } = store.getState()

  expect(dialog()).toBeNull()
  expect(center.groups[center.activeGroup]!.active).toBe(tabId(terminalTab(3, SELF_NODE)))
  await choose(projectItem(container, APP.id), PROJECT_MENU, "remove-project")
  jumpTo(dialog()!, APP_SESSION.title)
  await settle()

  expect(dialog()).toBeNull()
  expect(router.state.location.pathname).toBe(`/sessions/${OPEN_SESSION}`)
})

test("a removal lists the sessions that refuse it first", () => {
  const idle = { id: OTHER_SESSION, title: "Idle", cwd: MAIN, updated_at: 1 }
  const project: Project = { ...APP, worktrees: [{ ...APP.worktrees![0]!, sessions: [idle] }, { ...APP.worktrees![1]!, sessions: [APP_SESSION] }] }
  const state = { known: {}, sessions: {}, unseenSessions: {}, terminals: [], browserPages: {}, browserNews: {}, center: DEFAULT_LAYOUT }
  const working = { [OPEN_SESSION]: { session: OPEN_SESSION, state: "working", subagents: [], more: 0, holder: { kind: "self" } } as unknown as SessionStatus }

  const [sessions] = removalPreview({ ...state, statuses: working } as unknown as RemovalState, project)

  expect(sessions!.items).toEqual([
    { name: APP_SESSION.title, state: WORKING, jump: { kind: "session", id: OPEN_SESSION } },
    { name: idle.title, jump: { kind: "session", id: OTHER_SESSION } },
  ])
})

const TERMINAL_ID = 7
const COMMAND = "bun dev"
const CHANGED = "src/login.ts"
const BLOCKED = {
  error: DIRTY,
  blockers: [
    { kind: "session", id: OPEN_SESSION, name: APP_SESSION.title, state: "elsewhere" },
    { kind: "file", path: CHANGED },
    { kind: "terminal", id: TERMINAL_ID },
    { kind: "terminal", id: TERMINAL_ID + 1 },
  ],
}

test("a refusal links the sessions, changed files and listed terminals it names", async () => {
  const router = routerAt(HOME)
  await router.load()
  const { store, container } = await shown([APP], () => Response.json(BLOCKED, { status: CONFLICT }), router)
  act(() => {
    store.getState().hearTerminals(SELF_NODE, [{ id: TERMINAL_ID, cwd: LINKED, command: COMMAND, exited: false }])
    store.getState().pickProject(worktreeGroup(APP.worktrees![0]!))
  })

  await choose(container, WORKTREE_MENU, "remove-worktree")
  click(document.body, CONFIRM_REMOVE)
  await settle()
  const blockers = container.querySelector(`${WORKTREE_ROW} [data-testid="refusal-blockers"]`)!

  expect(container.querySelector(`${WORKTREE_ROW} ${REFUSAL}`)?.textContent).toBe(DIRTY)
  expect(jumps(blockers).map((link) => [link.textContent, link.title])).toEqual([
    [APP_SESSION.title, ""],
    ["login.ts", CHANGED],
    [COMMAND, ""],
  ])
  jumpTo(blockers, "login.ts")
  const diff = tabId({ kind: "diff", node: SELF_NODE, worktree: "login", path: CHANGED, target: "working" })
  const { center } = store.getState()

  expect(center.groups[center.activeGroup]!.active).toBe(diff)
  expect(store.getState().group).toEqual(LINKED_GROUP)
  jumpTo(blockers, APP_SESSION.title)
  await settle()

  expect(router.state.location.pathname).toBe(`/sessions/${OPEN_SESSION}`)
  click(container, `${REFUSAL} button`)
  expect(store.getState().refusalBlockers).toEqual({})
})

test.each([
  ["the picked row", LINKED_GROUP],
  ["another row", worktreeGroup(APP.worktrees![0]!)],
])("a link to a changed file of %s shows it in place of the page of a space", async (_, picked) => {
  const router = routerAt(OVERVIEW)
  const { store, container } = await shown([APP], () => Response.json(BLOCKED, { status: CONFLICT }), router)
  act(() => store.getState().pickProject(picked))
  await choose(container, WORKTREE_MENU, "remove-worktree")
  click(document.body, CONFIRM_REMOVE)
  await settle()

  jumpTo(container, "login.ts")

  expect(router.history.location.pathname).toBe(HOME)
})

test.each([
  ["a list", (answer: (response: Response) => void) => answer(Response.json([NOT_GIT]))],
  ["a failure", (answer: (response: Response) => void) => answer(new Response("gone\n", { status: UNAVAILABLE }))],
])("%s asked for before the latest list, answering after it, changes nothing", async (_, answerEarlier) => {
  const answers: ((response: Response) => void)[] = []
  const { store } = projectsStore(() => new Promise((resolve) => answers.push(resolve)))

  const earlier = store.getState().refreshProjects()
  const latest = store.getState().refreshProjects()
  const [answerFirst, answerLatest] = answers
  answerLatest!(Response.json([APP]))
  await latest
  answerEarlier(answerFirst!)
  await earlier

  expect(store.getState().projectTree).toEqual([APP])
  expect(store.getState().projectsError).toBeNull()
})

test.each([
  ["the main checkout", `${MAIN}/src`, false],
  ["a linked worktree", LINKED, false],
  ["a project outside git", `${NOTES}/drafts`, false],
  ["a sibling sharing the root's prefix", `${MAIN}-old`, true],
  ["a repository the list has not seen", UNSEEN, true],
])("a session opened in %s on a linked machine lists its projects again only when none holds it", async (_, cwd, again) => {
  const remotePath = projectsPath(NODE)
  const { store, asked } = projectsStore((request) => (request.path === remotePath ? Response.json([APP, NOT_GIT, UNSEEN_PROJECT]) : Response.json([])))
  store.setState({ nodeListing: { kind: "listed", nodes: [REMOTE_NODE] }, nodeProjects: { [NODE]: [APP, NOT_GIT] } })

  await store.getState().refreshProjectsFor(cwd, NODE)

  expect(asked.filter((request) => request.path === remotePath)).toHaveLength(again ? 1 : 0)
  expect(store.getState().nodeProjects[NODE]!.map((project) => project.id)).toEqual(
    (again ? [APP, NOT_GIT, UNSEEN_PROJECT] : [APP, NOT_GIT]).map((project) => project.id)
  )
})

test("a session opened on the server's own node asks for no projects, which the event stream tells", async () => {
  const { store, asked } = projectsStore(listing([UNSEEN_PROJECT]))
  store.setState({ projectTree: [APP] })

  await store.getState().refreshProjectsFor(UNSEEN)

  expect(asked).toEqual([])
})

/** The server's own projects and a linked machine's, which holds one at
 * `REMOTE_ROOT` under the same project ID as the server's own. */
async function twoMachines(node: LinkedNode, change: Answer = () => new Response(null, { status: 204 })) {
  const remote: Project = { ...APP, root: REMOTE_ROOT, worktrees: null }
  const own = listing([APP], change)
  const store = projectsStore((asked) =>
    asked.method === "GET" && asked.path === projectsPath(NODE) ? Response.json([remote]) : own(asked)
  )
  store.store.setState({ nodeListing: { kind: "listed", nodes: [node] } })
  await store.store.getState().refreshProjects()
  const container = mount(store.store)
  const groups = () => [...container.querySelectorAll(MACHINE_GROUP)].map((group) => group.getAttribute("data-node"))
  const machine = () => container.querySelector(`${MACHINE_GROUP}[data-node="${NODE}"]`)
  return { ...store, container, groups, machine }
}

test("a linked machine's projects list under its name, after the server's own", async () => {
  const { container, groups, machine, newSession } = await twoMachines(REMOTE_NODE)

  expect(groups()).toEqual([SELF_NODE, NODE])
  expect(machine()?.textContent).toContain(MACHINE_LABEL)
  expect(machine()?.querySelector(PROJECT_ROW)?.getAttribute("title")).toBe(REMOTE_ROOT)
  click(container, `${MACHINE_GROUP}[data-node="${NODE}"] [data-testid="project-new-chat"]`)
  await settle()

  expect(newSession.mock.calls).toEqual([[REMOTE_ROOT, undefined, NODE, undefined, undefined, null]])
})

test("a machine that goes offline keeps what it listed, and changes none of it", async () => {
  const { store, machine } = await twoMachines(REMOTE_NODE)

  act(() => store.setState({ nodeListing: { kind: "listed", nodes: [{ ...REMOTE_NODE, online: false }] } }))

  expect(machine()?.textContent).toContain(`${MACHINE_LABEL} · ${OFFLINE}`)
  expect(machine()?.querySelector(PROJECT_ROW)?.getAttribute("title")).toBe(REMOTE_ROOT)
  expect((machine()?.querySelector('[data-testid="project-new-chat"]') as HTMLButtonElement).disabled).toBe(true)
  expect(machine()?.querySelector('[data-testid="add-project"]')).toBeNull()
})

test("a revoked machine leaves the sidebar", async () => {
  const { store, groups } = await twoMachines(REMOTE_NODE)

  act(() => store.setState({ nodeListing: { kind: "listed", nodes: [{ ...REMOTE_NODE, revoked_at: SEEN }] } }))

  expect(groups()).toEqual([SELF_NODE])
})

test("a machine's refusal shows on its own row, never on the server's row of the same ID", async () => {
  const { store, container, machine, changes } = await twoMachines(
    REMOTE_NODE,
    () => new Response(`${STOPPING}\n`, { status: UNAVAILABLE })
  )

  await act(() => store.getState().addProject(REMOTE_ROOT, NODE))

  expect(changes()).toEqual([{ path: projectsPath(NODE), method: "POST", body: { path: REMOTE_ROOT } }])
  expect(machine()?.querySelector(REFUSAL)?.textContent).toBe(STOPPING)
  expect(container.querySelector(`${MACHINE_GROUP}[data-node="${SELF_NODE}"] ${REFUSAL}`)).toBeNull()
})

test("a project marks what the sessions of all its checkouts do, a worktree what its own do, how many share it, and what they run", async () => {
  const { store, container } = await unfolded([APP, NOT_GIT])
  const listed = (id: string, cwd: string) => ({ id, cwd, title: null, name: id })
  const status = (session: string, state: SessionStatus["state"], more = 0, shells?: number): SessionStatus => ({
    session,
    state,
    holder: "server",
    subagents: [],
    more,
    shells,
  })
  act(() =>
    store.setState({
      known: {
        busy: listed("busy", MAIN),
        busier: listed("busier", `${MAIN}/src`),
        asks: listed("asks", `${LINKED}/src`),
        failed: listed("failed", LINKED),
      },
      statuses: {
        busy: status("busy", "working", SUBAGENTS),
        busier: status("busier", "working", 0, SHELLS),
        asks: status("asks", { blocked: "permission" }),
        failed: status("failed", "error", SUBAGENTS),
        unlisted: status("unlisted", "error"),
      },
    })
  )
  const marked = (row: Element): Record<string, string | undefined> | null => {
    const mark = row.querySelector<HTMLElement>(ACTIVITY)
    return mark && { ...mark.dataset, said: mark.title }
  }

  expect([...container.querySelectorAll(PROJECT_ROW)].map(marked)).toEqual([
    {
      testid: "activity",
      attention: "approval",
      count: "1",
      subagents: String(2 * SUBAGENTS),
      shells: String(SHELLS),
      said: `Approval, ${subagentsLabel(2 * SUBAGENTS)}, ${shellsLabel(SHELLS)}`,
    },
    null,
  ])
  expect([...container.querySelectorAll(WORKTREE_ROW)].map(marked)).toEqual([
    { testid: "activity", attention: "approval", count: "1", subagents: String(SUBAGENTS), said: `Approval, ${subagentsLabel(SUBAGENTS)}` },
  ])
})

test("activity rows share a session's placement while its turn changes and follow it when it moves", async () => {
  const { store, container } = await unfolded([APP, NOT_GIT])
  const id = OPEN_SESSION
  const cwd = mock(() => LINKED)
  const row = { id, title: null, name: id, get cwd() { return cwd() } }
  const marks = () => [...container.querySelectorAll(`${PROJECT_ROW}, ${WORKTREE_ROW}`)].map(row => row.querySelector(ACTIVITY)?.getAttribute("data-attention") ?? null)
  act(() => store.setState({ known: { [id]: row }, unseenSessions: { [id]: true } }))
  expect(marks()).toEqual(["unseen", "unseen", null])
  expect(cwd).toHaveBeenCalledTimes(1)

  const running = reduce(emptySession(id, LINKED), [{ type: "turn-started", promptId: "p1" }])
  act(() => store.setState({ sessions: { [id]: running } }))
  expect(marks()).toEqual(["working", "working", null])
  expect(cwd).toHaveBeenCalledTimes(1)

  act(() => store.setState({ known: { [id]: { ...row, cwd: NOTES } } }))
  expect(marks()).toEqual([null, null, "working"])
  act(() => store.setState({ unseenSessions: {} }))
  expect(marks()).toEqual([null, null, null])
})

const MAKER = "maker"
const MAKER_TITLE = "Split the signup"
const NESTED = "/work/app.worktrees/signup"
const NESTED_BRANCH = "feature/signup"
const FROM_MAIN = "/work/app.worktrees/fix"
const FROM_MAIN_BRANCH = "fix/typo"
const NESTED_SESSION = "nested"
const ORIGIN = '[data-testid="worktree-origin"]'
const FOLD = '[data-testid="fold-worktrees"]'
const UNDER = '[data-testid="worktrees-under"]'

const madeIn = (cwd: string): WorktreeOrigin => ({ session: MAKER, title: MAKER_TITLE, cwd, added_in: cwd })
const NESTING: Project = {
  ...APP,
  worktrees: [
    ...APP.worktrees!,
    { ...worktree("signup", NESTED, NESTED_BRANCH, false), origin: madeIn(`${LINKED}/src`) },
    { ...worktree("fix", FROM_MAIN, FROM_MAIN_BRANCH, false), origin: madeIn(MAIN) },
  ],
}
const rowOf = (container: HTMLElement, root: string) => container.querySelector(`${WORKTREE_ROW} button[title="${root}"]`)!.closest("li")!
/** Each row of `list` and the rows under it, by branch. */
const nested = (list: Element | null): unknown[] =>
  [...(list?.children ?? [])].map((row) => [row.querySelector('[data-sidebar="menu-sub-button"]')!.textContent, nested(row.querySelector(`:scope > ${UNDER}`))])

test("a worktree a session added sits under the linked worktree the session works in, or at the top from the main checkout, and names the session", async () => {
  const { container } = await unfolded([NESTING])

  expect(nested(container.querySelector(WORKTREE_LIST))).toEqual([
    [`main${PRIMARY}`, []],
    [BRANCH, [[NESTED_BRANCH, []]]],
    [FROM_MAIN_BRANCH, []],
  ])
  expect([LINKED, NESTED, FROM_MAIN].map((root) => rowOf(container, root).querySelector<HTMLElement>(`:scope > div ${ORIGIN}`)?.title ?? null)).toEqual([
    null,
    `${MADE_BY} ${MAKER_TITLE}`,
    `${MADE_BY} ${MAKER_TITLE}`,
  ])
})

test.each([[32, 400, 0, 3], [44, 400, 0, 3], [44, 240, 0, 2], [44, 240, 60, 1]])("revealing a nested worktree reserves its ancestors at row height %i and viewport %i with %i covered at the top", async (height, viewport, covered, pinned) => {
  const { store, container } = await unfolded([NESTING])
  const nav = container.querySelector<HTMLElement>(".project-nav")!
  const header = nav.querySelector<HTMLElement>(".project-pin")!
  const target = rowOf(container, NESTED).querySelector<HTMLElement>(`button[title="${NESTED}"]`)!
  Object.defineProperty(nav, "clientHeight", { value: viewport })
  nav.style.setProperty("--list-top", `${covered}px`)
  nav.getBoundingClientRect = () => new DOMRect(0, 100, 300, viewport)
  header.getBoundingClientRect = () => new DOMRect(0, 100, 300, height)
  target.getBoundingClientRect = () => new DOMRect(0, 110, 300, height)
  nav.scrollTop = 500
  act(() => store.getState().pickProject(worktreeGroup(NESTING.worktrees![2]!)))
  expect(nav.scrollTop).toBe(510 - covered - pinned * height)
  expect(nav.querySelectorAll(".project-pin")).toHaveLength(3)
  expect(header.contains(nav.querySelector('[data-testid="add-project"]'))).toBe(true)
  expect(rowOf(container, FROM_MAIN).querySelector(".project-pin")).toBeNull()
})

test("folding a pinned branch keeps the fold control in place and releases its slot", async () => {
  const { container } = await unfolded([NESTING])
  const nav = container.querySelector<HTMLElement>(".project-nav")!
  const item = rowOf(container, LINKED)
  const pin = item.querySelector<HTMLElement>(".project-pin")!
  nav.scrollTop = 300
  item.getBoundingClientRect = () => new DOMRect(0, -80, 300, 240)
  pin.getBoundingClientRect = () => new DOMRect(0, 64, 300, 32)
  click(container, FOLD)
  expect(nav.scrollTop).toBe(156)
  expect(item.querySelector(".project-pin")).toBeNull()
  expect(item.querySelector(UNDER)).toBeNull()
})

test("folding either ancestor and reselecting a worktree keep its chat, list and layout intact", async () => {
  const router = routerAt(HOME)
  const { store, container } = await unfolded([NESTING], undefined, router)
  const target = `${WORKTREE_ROW} button[title="${NESTED}"]`
  click(container, target)
  act(() => store.getState().placeChat(chatTab(OPEN_SESSION, SELF_NODE), "retarget"))
  await act(() => router.navigate({ to: "/sessions/$sessionId", params: { sessionId: OPEN_SESSION } }))
  const before = store.getState().center
  const pickProject = mock(store.getState().pickProject)
  act(() => store.setState({ pickProject }))
  click(container, target)
  click(container, FOLD)
  expect(rowOf(container, LINKED).querySelector('[aria-current="location"]')).not.toBeNull()
  click(container, '[data-testid="fold-project"]')
  expect(container.querySelector(PROJECT_ROW)?.getAttribute("aria-current")).toBe("location")
  await settle()
  expect(router.state.location.pathname).toBe(`/sessions/${OPEN_SESSION}`)
  expect(store.getState().center).toBe(before)
  expect(pickProject).not.toHaveBeenCalled()
})

test("a worktree's maker chip says what the session does now and opens it", async () => {
  const { store, container } = await unfolded([NESTING])
  const open = mock((_target: unknown, _placement?: unknown) => undefined)
  act(() =>
    store.setState({
      open,
      statuses: { [MAKER]: { session: MAKER, state: "working", holder: "server", subagents: [], more: 0 } as SessionStatus },
    })
  )
  const chip = rowOf(container, NESTED).querySelector<HTMLElement>(ORIGIN)!

  expect([chip.dataset.attention, chip.title]).toEqual(["working", `${MADE_BY} ${MAKER_TITLE}, ${ATTENTION_LABELS.working}`])
  act(() => chip.click())
  expect(open.mock.calls).toEqual([[{ id: MAKER, title: MAKER_TITLE, cwd: `${LINKED}/src` }, "tab"]])
  expect(store.getState().group).toBeNull()
})

test("a folded worktree hides the worktrees under it, marks what they do too, stays folded, and shows them once one is picked", async () => {
  const { store, container } = await unfolded([NESTING])
  act(() =>
    store.setState({
      known: { [NESTED_SESSION]: { id: NESTED_SESSION, cwd: NESTED, title: null, name: NESTED_SESSION } },
      statuses: { [NESTED_SESSION]: { session: NESTED_SESSION, state: "working", holder: "server", subagents: [], more: 0 } as SessionStatus },
    })
  )
  const linked = () => rowOf(container, LINKED)
  const mark = () => linked().querySelector<HTMLElement>(`:scope > div ${ACTIVITY}`)?.dataset.attention ?? null
  expect(mark()).toBeNull()

  click(container, FOLD)
  expect([linked().querySelector(UNDER), mark()]).toEqual([null, "working"])
  for (const root of mounted.splice(0)) act(() => root.unmount())
  const remounted = mount(store)
  expect(rowOf(remounted, LINKED).querySelector(UNDER)).toBeNull()

  act(() => store.getState().pickProject(worktreeGroup(NESTING.worktrees![2]!)))
  expect(rowOf(remounted, LINKED).querySelector(`${UNDER} button[title="${NESTED}"]`)).not.toBeNull()
})

const SOLO_ROOT = "/work/solo"
const TRUNK = "trunk"
const SOLO_MAIN = worktree("solo-main", SOLO_ROOT, TRUNK, true)
const SOLO: Project = { id: "solo", root: SOLO_ROOT, name: "solo", worktrees: [SOLO_MAIN], sessions: [] }
const SOLO_CHECKOUT = worktreeGroup(SOLO_MAIN)
const OTHER: Project = {
  id: "other",
  root: "/work/other",
  name: "other",
  worktrees: [worktree("other-main", "/work/other", "main", true), worktree("other-topic", "/work/other.worktrees/topic", "topic", false)],
  sessions: [],
}
const NEW_WORKTREE_FORM = '[data-testid="new-worktree-form"]'
const LEGACY_FOLDED_KEY = "caudra-sidebar-folded-"
const LEGACY_FOLDED = "folded"

const projectRow = (container: HTMLElement, id: string) => container.querySelector<HTMLElement>(`[data-project-id="${id}"]`)!
const unfoldedOf = (container: HTMLElement, id: string) => projectItem(container, id).querySelector(WORKTREE_LIST) !== null

test("a lone main checkout shares its project's row, names its branch, and stands for either scope", async () => {
  const { store, container } = await shown([APP, SOLO])
  const item = projectItem(container, SOLO.id)
  const row = projectRow(container, SOLO.id)

  expect([item.querySelector(FOLD_PROJECT), item.querySelector(WORKTREE_LIST), item.querySelector(PROJECT_BRANCH)?.textContent]).toEqual([null, null, TRUNK])
  act(() => store.getState().pickProject(SOLO_CHECKOUT))
  expect(row.getAttribute("aria-current")).toBe("true")
  act(() => row.click())
  expect(store.getState().group).toEqual(SOLO_CHECKOUT)
  act(() => store.getState().pickProject(APP_GROUP))
  expect(row.getAttribute("aria-current")).toBeNull()
  act(() => row.click())
  expect(store.getState().group).toEqual(projectGroup(SOLO))
  expect(row.getAttribute("aria-current")).toBe("true")
})

test("a lone checkout in detached HEAD says so rather than naming a branch", async () => {
  const { container } = await shown([{ ...SOLO, worktrees: [{ ...SOLO_MAIN, branch: null }] }])

  expect(projectItem(container, SOLO.id).querySelector(PROJECT_BRANCH)?.textContent).toBe(DETACHED)
})

test("a lone checkout's menu offers the other scope only once it keeps tabs of its own", async () => {
  const { store, container } = await shown([SOLO])
  const item = projectItem(container, SOLO.id)
  await openMenu(item, PROJECT_MENU)
  expect([menuItem(SHOW_CHECKOUT_TABS), menuItem(SHOW_PROJECT_TABS)]).toEqual([undefined, undefined])
  act(() => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))

  act(() => store.getState().pickProject(SOLO_CHECKOUT))
  act(() => store.getState().pickProject(projectGroup(SOLO)))
  await openMenu(item, PROJECT_MENU)
  expect(menuItem(SHOW_PROJECT_TABS)).toBeUndefined()
  act(() => menuItem(SHOW_CHECKOUT_TABS)!.click())

  expect(store.getState().group).toEqual(SOLO_CHECKOUT)
})

test("a new worktree of a lone checkout opens the form on its row, then lists both under a fold, and the row goes back once one is left", async () => {
  const created = worktree("solo-topic", `${SOLO_ROOT}.worktrees/topic`, NEW_BRANCH, false)
  const { store, container, changes } = await shown([SOLO], () => Response.json(created, { status: 201 }))
  act(() => store.getState().pickProject(SOLO_CHECKOUT))

  await choose(container, PROJECT_MENU, "new-worktree")
  type(container, NEW_WORKTREE_FORM, NEW_BRANCH)
  await settle()
  act(() => store.getState().hearProjects(SELF_NODE, [{ ...SOLO, worktrees: [SOLO_MAIN, created] }]))
  const item = projectItem(container, SOLO.id)

  expect(changes()).toEqual([{ path: projectWorktreesPath(SOLO.id), method: "POST", body: { branch: NEW_BRANCH } }])
  expect(store.getState().group).toEqual(worktreeGroup(created))
  expect([item.querySelector(PROJECT_BRANCH), item.querySelector(FOLD_PROJECT)?.getAttribute("aria-expanded")]).toEqual([null, "true"])
  expect(item.querySelector('[data-testid="main-checkout"]')?.textContent).toBe(`${TRUNK}${PRIMARY}`)
  expect([...item.querySelectorAll(WORKTREE_ROW)].map((row) => row.textContent)).toEqual([NEW_BRANCH])

  act(() => store.getState().hearProjects(SELF_NODE, [SOLO]))

  expect([item.querySelector(FOLD_PROJECT), item.querySelector(WORKTREE_LIST), item.querySelector(PROJECT_BRANCH)?.textContent]).toEqual([null, null, TRUNK])
})

test("only the active project starts unfolded, and a chevron's choice outlasts picking elsewhere and a remount", async () => {
  const { store, container } = await shown([APP, OTHER])
  expect([unfoldedOf(container, APP.id), unfoldedOf(container, OTHER.id)]).toEqual([false, false])

  act(() => store.getState().pickProject(APP_GROUP))
  expect([unfoldedOf(container, APP.id), unfoldedOf(container, OTHER.id)]).toEqual([true, false])
  act(() => store.getState().pickProject(projectGroup(OTHER)))
  expect([unfoldedOf(container, APP.id), unfoldedOf(container, OTHER.id)]).toEqual([false, true])
  unfold(container, APP.id)
  unfold(container, OTHER.id)
  expect([unfoldedOf(container, APP.id), unfoldedOf(container, OTHER.id)]).toEqual([true, false])
  expect(projectRow(container, OTHER.id).getAttribute("aria-current")).toBe("true")

  for (const root of mounted.splice(0)) act(() => root.unmount())
  const remounted = mount(store)
  expect([unfoldedOf(remounted, APP.id), unfoldedOf(remounted, OTHER.id)]).toEqual([true, false])
})

test("a project an earlier version folded stays folded while active", async () => {
  localStorage.setItem(`${LEGACY_FOLDED_KEY}${APP_GROUP.sessions}`, LEGACY_FOLDED)
  const { store, container } = await shown([APP])

  act(() => store.getState().pickProject(APP_GROUP))

  expect(unfoldedOf(container, APP.id)).toBe(false)
})

test("a newly picked worktree shows under a folded project until the pick moves on, and folding it again keeps it folded", async () => {
  const { store, container } = await unfolded([APP])
  unfold(container)
  const row = projectRow(container, APP.id)

  act(() => store.getState().pickProject(LINKED_GROUP))
  expect([unfoldedOf(container, APP.id), row.getAttribute("aria-current")]).toEqual([true, null])
  act(() => store.getState().pickProject(null))
  expect(unfoldedOf(container, APP.id)).toBe(false)
  act(() => store.getState().pickProject(LINKED_GROUP))
  unfold(container)
  expect([unfoldedOf(container, APP.id), row.getAttribute("aria-current")]).toEqual([false, "location"])

  for (const root of mounted.splice(0)) act(() => root.unmount())
  expect(unfoldedOf(mount(store), APP.id)).toBe(false)
})
