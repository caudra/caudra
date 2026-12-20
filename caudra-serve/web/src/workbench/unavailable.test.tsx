import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { emptySession } from "@/chat/reducer"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { projectGroup, projectsPath, worktreeGroup, type Project, type SessionGroup, type Worktree } from "@/projects/api"
import { appRouter, type AppRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { notARepository, OUTSIDE_PROJECTS, PICK_WORKTREE } from "@/workbench/model"
import WorkbenchHosts from "./hosts"
import WorkbenchPanel from "./panel"
import WorkbenchPicker from "./picker"

const MAIN = "/work/app"
const LINKED = "/work/app.worktrees/login"
const NOTES = "/work/notes"
const ELSEWHERE = "/tmp/scratch"
const HOME = "/"
const PANEL = "changes"
const SESSION = "s1"
const UNAVAILABLE = '[data-testid="workbench-unavailable"]'
const CHOICE = '[data-testid="worktree-choice"]'
const WORKTREE_ROW = '[data-testid="worktree"]'
const FOLD_PROJECT = '[data-testid="fold-project"]'
const CHANGES_OUTSIDE_GIT = '[data-testid="changes-outside-git"]'
const ALL_SURFACES = { panel: true, caudra: true, center: true }
const QUICK_OPEN_INPUT = 'input[aria-label="File name"]'

const worktree = (id: string, root: string, branch: string, main: boolean): Worktree => ({ id, root, branch, main, sessions: [] })
const LOGIN = worktree("login", LINKED, "feature/login", false)
const APP: Project = { id: "app", root: MAIN, name: "app", worktrees: [worktree("main", MAIN, "main", true), LOGIN], sessions: [] }
const NOT_GIT: Project = { id: "notes", root: NOTES, name: "notes", worktrees: null, sessions: [] }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const realFetch = globalThis.fetch
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  localStorage.clear()
  globalThis.fetch = realFetch
})

const answer = (async (path: string) =>
  path === projectsPath() ? Response.json([APP, NOT_GIT]) : new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch

async function listed(): Promise<AppStore> {
  globalThis.fetch = answer
  const store = createAppStore({
    fetch: answer,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online", listSessions: async () => ({ sessions: [], nextCursor: null }) })
  await store.getState().refreshProjects()
  return store
}

async function mount(store: AppStore, router: AppRouter, children: ReactNode) {
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <TooltipProvider><SidebarProvider>{children}</SidebarProvider></TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
}

const routerAt = (path: string) => appRouter(createMemoryHistory({ initialEntries: [path] }))
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

function clickRow(selector: string) {
  const row = document.querySelector<HTMLElement>(selector)
  expect(row).toBeInstanceOf(HTMLElement)
  act(() => row!.click())
}

test("with nothing picked, the panel says why and lists the worktrees to pick", async () => {
  const store = await listed()
  await mount(store, routerAt(HOME), <WorkbenchPanel />)

  const unavailable = document.querySelector(UNAVAILABLE)!
  expect(unavailable.textContent).toContain(PICK_WORKTREE)
  expect(unavailable.querySelector(WORKTREE_ROW)).toBeNull()
  clickRow(`${UNAVAILABLE} ${FOLD_PROJECT}`)
  expect(unavailable.querySelector(`${WORKTREE_ROW} button[title="${LINKED}"]`)).not.toBeNull()
  expect(unavailable.querySelector('[data-testid="all-projects"]')).toBeNull()
})

test("picking a worktree in the panel leaves the open session for that worktree", async () => {
  const store = await listed()
  const router = routerAt(`/sessions/${SESSION}?panel=${PANEL}`)
  await mount(store, router, <WorkbenchPanel />)

  clickRow(`${UNAVAILABLE} ${FOLD_PROJECT}`)
  clickRow(`${UNAVAILABLE} ${WORKTREE_ROW} button[title="${LINKED}"]`)
  await settle()

  expect(store.getState().group).toEqual(worktreeGroup(LOGIN))
  expect(router.state.location.pathname).toBe(HOME)
  expect(router.state.location.search).toEqual({ panel: PANEL })
  expect(document.querySelector(UNAVAILABLE)).toBeNull()
})

test.each([
  ["a picked project outside git", projectGroup(NOT_GIT), null],
  ["a session in a project outside git", null, NOTES],
])("%s shows its files, and Changes says it is not a Git repository", async (_, group, cwd) => {
  const store = await listed()
  act(() => {
    store.getState().pickProject(group)
    if (cwd) store.setState({ sessions: { [SESSION]: emptySession(SESSION, cwd) } })
  })
  await mount(store, routerAt(cwd ? `/sessions/${SESSION}?panel=${PANEL}` : `${HOME}?panel=${PANEL}`), <>
    <WorkbenchHosts withCurrent surfaces={ALL_SURFACES} />
    <WorkbenchPanel />
  </>)
  await settle()

  expect(document.querySelector(UNAVAILABLE)).toBeNull()
  expect(document.querySelector(CHANGES_OUTSIDE_GIT)?.textContent).toBe(notARepository(NOT_GIT.name))
})

async function sessionOutsideProjects(group: SessionGroup | null): Promise<AppStore> {
  const store = await listed()
  act(() => {
    store.getState().pickProject(group)
    store.setState({ sessions: { [SESSION]: emptySession(SESSION, ELSEWHERE) } })
  })
  return store
}

test("with a session outside every project, the panel and Quick open show the picked worktree", async () => {
  const store = await sessionOutsideProjects(worktreeGroup(LOGIN))
  await mount(store, routerAt(`/sessions/${SESSION}?panel=${PANEL}`), <>
    <WorkbenchPanel />
    <WorkbenchPicker kind="quick" close={() => undefined} />
  </>)

  expect(document.querySelector(UNAVAILABLE)).toBeNull()
  expect(document.querySelector(CHOICE)).toBeNull()
  expect(document.querySelector(QUICK_OPEN_INPUT)).not.toBeNull()
  expect(document.body.textContent).toContain(LINKED)
})

test("with a session outside every project and every project listed, the panel says why", async () => {
  const store = await sessionOutsideProjects(null)
  await mount(store, routerAt(`/sessions/${SESSION}?panel=${PANEL}`), <WorkbenchPanel />)

  expect(document.querySelector(UNAVAILABLE)?.textContent).toContain(OUTSIDE_PROJECTS)
})

test("Quick open with no worktree lists the worktrees, and a pick turns it into Quick open there", async () => {
  const store = await listed()
  await mount(store, routerAt(HOME), <WorkbenchPicker kind="quick" close={() => undefined} />)

  expect(document.body.textContent).toContain(PICK_WORKTREE)
  expect(document.querySelector(QUICK_OPEN_INPUT)).toBeNull()
  clickRow(`${CHOICE} ${FOLD_PROJECT}`)
  clickRow(`${CHOICE} ${WORKTREE_ROW} button[title="${LINKED}"]`)
  await settle()

  expect(document.querySelector(CHOICE)).toBeNull()
  expect(document.querySelector(QUICK_OPEN_INPUT)).not.toBeNull()
  expect(document.body.textContent).toContain(LINKED)
})
