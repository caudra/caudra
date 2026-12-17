import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { DOCS_PATH, type DocsFound, type DocsHit } from "@/docs/api"
import { SELF_NODE } from "@/lib/node"
import { COMPARE_ACTIONS } from "#web/workbench/compare-selection"
import Palette, { NO_RESULTS, PICK_TO_SEARCH, PROJECTS_GROUP, type PaletteAction } from "#web/palette/palette"
import { worktreeGroup, type Project, type Worktree } from "@/projects/api"
import { appRouter } from "#web/router"
import { searchPath, type SessionMatch, type SessionSearch } from "@/sessions/api"
import { INDEXING } from "#web/sessions/session-list"
import { createAppStore, StoreContext } from "@/store"

const WORDS = "woven-saffron"
const SETTLE_TIMEOUT_MS = 2000
const SEARCHED = `${searchPath()}?${new URLSearchParams({ q: WORDS })}`
const MATCH: SessionMatch = {
  id: "s1",
  title: "Research",
  cwd: "/work/app",
  time: "2026-11-03T10:00:00Z",
  snippet: [{ text: WORDS, matched: true }],
}
const LOGIN_BRANCH = "feature/login"
const LOGIN: Worktree = { id: "login", root: "/work/app.worktrees/login", branch: LOGIN_BRANCH, main: false, sessions: [] }
const APP: Project = {
  id: "app",
  root: "/work/app",
  name: "app",
  worktrees: [{ id: "main", root: "/work/app", branch: "main", main: true, sessions: [] }, LOGIN],
  sessions: [],
}
const NOT_GIT: Project = { id: "notes", root: "/work/notes", name: "notes", worktrees: null, sessions: [] }
const DOCS_SEARCHED = `${DOCS_PATH}/search?`
const FILE_WORKTREE = { node: SELF_NODE, worktree: "main" }
const COMPARED_FILE = "src/a.ts"
const NOTHING_IN_DOCS: DocsFound = { matched: 0, corrections: [], hits: [] }
const DOCS_HIT: DocsHit = {
  page: "serve",
  pageTitle: "Web UI",
  anchor: "devices",
  title: "Devices",
  snippet: [{ text: WORDS, matched: true }],
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const realFetch = globalThis.fetch
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
  globalThis.fetch = realFetch
})

/** Serves each session search the next of `answers`, holding it until its
 * turn comes, and counts the searches asked for. A docs search finds
 * `docs`. */
function serving(answers: Promise<SessionSearch>[], docs: DocsFound = NOTHING_IN_DOCS) {
  const searched: string[] = []
  globalThis.fetch = (async (path: string) => {
    if (path.startsWith(DOCS_SEARCHED)) return Response.json(docs)
    searched.push(path)
    return Response.json(await answers[searched.length - 1])
  }) as typeof globalThis.fetch
  return searched
}

async function mountPalette({ actions = [], reveal }: { actions?: PaletteAction[]; reveal?: () => void } = {}) {
  const store = createAppStore({
    fetch: async () => Response.json({}),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ listSessions: async () => ({ sessions: [], nextCursor: null }) })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <Palette close={() => undefined} actions={actions} reveal={reveal} />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { store, router }
}

function type(text: string) {
  const input = document.querySelector<HTMLInputElement>('[aria-label="Search everything"]')!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

const shown = () => document.body.textContent ?? ""

test("an action alias finds the original command without leaving the current page", async () => {
  const ran: string[] = []
  await mountPalette({ actions: [{ id: "env", label: "Open Env & secrets", aliases: "Hub environment", run: () => ran.push("env") }], reveal: () => ran.push("reveal") })
  type("> hub secrets")
  const result = document.querySelector<HTMLElement>('[role="option"]')!
  expect(result.textContent).toContain("Open Env & secrets")
  await act(async () => result.click())
  expect(ran).toEqual(["env"])
})

/** Lets the palette's timers and answers land, a turn at a time, until
 * `check` holds. */
async function settled(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
  }
}

test("a search the index is still catching up for shows it indexing, and asks again until it has caught up", async () => {
  let complete!: (answer: SessionSearch) => void
  const searched = serving([
    Promise.resolve({ matches: [], indexing: true }),
    new Promise((resolve) => (complete = resolve)),
  ])
  await mountPalette()

  type(WORDS)
  await settled(() => searched.length === 2 && shown().includes(INDEXING))

  expect(shown()).not.toContain(NO_RESULTS)
  await act(async () => complete({ matches: [MATCH], indexing: false }))
  await settled(() => shown().includes(MATCH.title))
  expect(shown()).not.toContain(INDEXING)
  expect(searched).toEqual([SEARCHED, SEARCHED])
})

test("a search the index has caught up with says when nothing matched", async () => {
  const searched = serving([Promise.resolve({ matches: [], indexing: false })])
  await mountPalette()

  type(WORDS)
  await settled(() => shown().includes(NO_RESULTS))

  expect(searched).toEqual([SEARCHED])
})

test("with no worktree, a checkout the search names is listed under Projects, and choosing it picks it", async () => {
  serving([Promise.resolve({ matches: [], indexing: false })])
  const { store } = await mountPalette()
  act(() => store.setState({ projectTree: [APP, NOT_GIT] }))

  type(LOGIN_BRANCH)
  const options = () => [...document.querySelectorAll<HTMLButtonElement>(`[role="group"][aria-label="${PROJECTS_GROUP}"] [role="option"]`)]
  await settled(() => options().length > 0)
  expect(options().map((option) => option.textContent)).toEqual([expect.stringContaining(LOGIN.root)])
  expect(shown()).toContain(PICK_TO_SEARCH)
  await act(async () => options()[0]!.click())

  expect(store.getState().group).toEqual(worktreeGroup(LOGIN))
})

test("an action query lists the active file's compare actions, and choosing one runs it", async () => {
  const { store } = await mountPalette()
  act(() => store.getState().openFile(FILE_WORKTREE, COMPARED_FILE, { keep: true }))

  type(">compare")
  const options = () => [...document.querySelectorAll<HTMLButtonElement>('[role="group"][aria-label="Actions"] [role="option"]')]
  expect(options().map((option) => option.textContent)).toEqual([COMPARE_ACTIONS.withRevision])
  await act(async () => options()[0]!.click())

  expect(store.getState().comparingRevision).toEqual({ worktree: FILE_WORKTREE, path: COMPARED_FILE, kind: "file" })
})

test.each([
  ["a session the search finds shows the workspace before it opens", WORDS, "In messages", ["reveal", "open"]],
  ["an action of the caller runs as given", ">Open Nodes", "Actions", ["action"]],
] as const)("%s", async (_, query, group, expected) => {
  serving([Promise.resolve({ matches: [MATCH], indexing: false })])
  const ran: string[] = []
  const { store } = await mountPalette({ actions: [{ id: "nodes", label: "Open Nodes", run: () => ran.push("action") }], reveal: () => ran.push("reveal") })
  act(() => store.setState({ open: () => void ran.push("open") }))

  type(query)
  const option = () => document.querySelector<HTMLButtonElement>(`[role="group"][aria-label="${group}"] [role="option"]`)
  await settled(() => option() !== null)
  await act(async () => option()!.click())

  expect(ran).toEqual([...expected])
})

test("a docs section the search finds opens in the Docs panel", async () => {
  serving([Promise.resolve({ matches: [], indexing: false })], { matched: 1, corrections: [], hits: [DOCS_HIT] })
  const { store, router } = await mountPalette()

  type(WORDS)
  const hit = () => document.querySelector<HTMLButtonElement>('[role="group"][aria-label="Docs"] [role="option"]')
  await settled(() => hit() !== null)
  expect(hit()!.textContent).toContain("Web UI › Devices")
  await act(async () => hit()!.click())

  expect(store.getState().docsPlace).toEqual({ doc: DOCS_HIT.page, section: DOCS_HIT.anchor })
  expect(router.state.location.search).toMatchObject({ panel: "docs", doc: DOCS_HIT.page, section: DOCS_HIT.anchor })
})
