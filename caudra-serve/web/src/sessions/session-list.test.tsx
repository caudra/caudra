import { afterEach, expect, mock, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { SidebarProvider } from "@/components/ui/sidebar"
import {
  HELD_PATH,
  PROJECTS_PATH,
  SEARCH_PATH,
  type ListedSession,
  type SessionMatch,
  type SessionPage,
} from "@/sessions/api"
import {
  IN_A_TERMINAL,
  NO_SESSIONS,
  noMatches,
  ProjectList,
  SEARCH_LABEL,
  SessionList,
  SESSIONS_LABEL,
  SHOW_MORE,
} from "@/sessions/session-list"
import { createAppStore, StoreContext, type AppStore } from "@/store"

const APP = "/work/app"
const DOCS = "/work/docs"
/** A project whose sessions are all older than the first page lists. */
const OLD = "/work/old"
const HOLDER_PID = 4242
const UNMATCHED = "zebra"
const SEARCH_FAILED = "the search index is busy"
const SERVER_ERROR = 503
/** How many sessions the server lists a page at a time. */
const PAGE = 100
const PAST_A_PAGE = PAGE + PAGE / 2
/** A session id an object's prototype answers to, held by nobody. */
const PROTOTYPE_KEY = "constructor"
const SHOW_MORE_BUTTON = '[data-testid="show-more-sessions"]'
const SESSION_ROW = '[data-testid="session-row"]'
const MATCH_ROW = '[data-testid="match"]'
const GROUP_LABEL = '[data-sidebar="group-label"]'

const listedIn = (id: string, cwd: string): ListedSession => ({ id, cwd, title: null, name: `session ${id}` })
/** Newest first, as the server lists them. */
const NEWEST_FIRST = [listedIn("s3", DOCS), listedIn("s2", APP), listedIn("s1", DOCS)]
const onePage = (sessions: ListedSession[]): SessionPage => ({ sessions, nextCursor: null })
const MATCH: SessionMatch = {
  id: "s2",
  title: "Fix the build",
  cwd: APP,
  time: "2026-10-24T10:00:00Z",
  snippet: [
    { text: "the ", matched: false },
    { text: "build", matched: true },
  ],
}

type Answer = (path: string) => Response
type ListSessions = (cwd: string | null, cursor?: string) => Promise<SessionPage>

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
})

function sessionsStore(answer: Answer, listSessions: ListSessions) {
  const fetched: string[] = []
  const store = createAppStore({
    fetch: (async (path: string) => {
      fetched.push(path)
      return answer(path)
    }) as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ listSessions })
  return { store, fetched }
}

function answering(projects: string[], matches: SessionMatch[] = []): Answer {
  return (path) => {
    if (path === HELD_PATH) {
      return Response.json([{ id: "s2", pid: HOLDER_PID }])
    }
    return Response.json(path === PROJECTS_PATH ? projects : matches)
  }
}

const heldAnswer = answering([DOCS, APP])

function withStore(store: AppStore, node: ReactNode) {
  return (
    <StoreContext.Provider value={store}>
      <SidebarProvider>{node}</SidebarProvider>
    </StoreContext.Provider>
  )
}

function sessionList(store: AppStore): string {
  store.getInitialState = store.getState
  return renderToStaticMarkup(withStore(store, <SessionList />))
}

function mount(store: AppStore, node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(withStore(store, node)))
  return container
}

function click(element: Element | null) {
  expect(element).toBeInstanceOf(HTMLElement)
  act(() => (element as HTMLElement).click())
}

/** `count` sessions in `cwd`, newest first, served a page at a time. */
function pagedIn(cwd: string, count: number) {
  const sessions = Array.from({ length: count }, (_, index) => listedIn(`p${index}`, cwd))
  const answered: Promise<SessionPage>[] = []
  const listSessions = mock((_cwd: string | null, cursor?: string) => {
    const start = Number(cursor ?? 0)
    const end = start + PAGE
    const page = Promise.resolve({
      sessions: sessions.slice(start, end),
      nextCursor: end < sessions.length ? String(end) : null,
    })
    answered.push(page)
    return page
  })
  return { sessions, listSessions, answered }
}

const rowIds = (container: HTMLElement) =>
  [...container.querySelectorAll(SESSION_ROW)].map((row) => row.getAttribute("data-session-id"))

test("the list keeps the server's newest-first order, names the projects the server lists, and marks held sessions", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))

  await store.getState().refreshSessions()

  expect(store.getState().listed).toEqual(NEWEST_FIRST)
  expect(store.getState().projects).toEqual([DOCS, APP])
  expect(store.getState().held).toEqual({ s2: HOLDER_PID })
  const markup = sessionList(store)
  const rows = [...markup.matchAll(/data-session-id="([^"]+)" data-held="(true|false)"/g)].map(([, id, held]) => [id, held])
  expect(rows).toEqual([
    ["s3", "false"],
    ["s2", "true"],
    ["s1", "false"],
  ])
  expect(markup.split(IN_A_TERMINAL).length - 1).toBe(1)
  expect(markup).not.toContain(SHOW_MORE)
})

test("a session whose id an object's prototype answers to is not held", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn(PROTOTYPE_KEY, APP)]))

  await store.getState().refreshSessions()

  expect(sessionList(store)).toContain(`data-session-id="${PROTOTYPE_KEY}" data-held="false"`)
})

test("picking a project lists only its sessions and keeps every project to pick", async () => {
  const listSessions = mock(async (cwd: string | null) =>
    onePage(NEWEST_FIRST.filter((session) => cwd === null || session.cwd === cwd))
  )
  const { store } = sessionsStore(heldAnswer, listSessions)
  await store.getState().refreshSessions()

  store.getState().pickProject(APP)
  await Promise.resolve()
  await store.getState().refreshSessions()

  expect(listSessions.mock.calls.map(([cwd]) => cwd)).toEqual([null, APP, APP])
  expect(store.getState().listed).toEqual([NEWEST_FIRST[1]!])
  expect(store.getState().projects).toEqual([DOCS, APP])
})

test("a project with more sessions than a page lists one page, and Show more adds the next from the same project", async () => {
  const { sessions, listSessions, answered } = pagedIn(APP, PAST_A_PAGE)
  const { store } = sessionsStore(heldAnswer, listSessions)
  store.setState({ project: APP })
  await store.getState().refreshSessions()
  const container = mount(store, <SessionList />)
  expect(rowIds(container)).toEqual(sessions.slice(0, PAGE).map((session) => session.id))

  click(container.querySelector(SHOW_MORE_BUTTON))
  await act(async () => void (await answered.at(-1)))

  expect(listSessions.mock.calls).toEqual([[APP], [APP, String(PAGE)]])
  expect(rowIds(container)).toEqual(sessions.map((session) => session.id))
  expect(container.querySelector(SHOW_MORE_BUTTON)).toBeNull()
})

test("a project whose sessions are all older than the first page is there to pick", async () => {
  const { listSessions } = pagedIn(APP, PAST_A_PAGE)
  const { store } = sessionsStore(answering([APP, OLD]), listSessions)

  await store.getState().refreshSessions()
  store.getInitialState = store.getState
  const markup = renderToStaticMarkup(withStore(store, <ProjectList />))

  expect(store.getState().listed!.some((session) => session.cwd === OLD)).toBe(false)
  expect(markup).toContain(`title="${OLD}"`)
})

test("a list asked for before the latest one, answering after it, changes nothing", async () => {
  const answers: ((page: SessionPage) => void)[] = []
  const { store } = sessionsStore(heldAnswer, () => new Promise((resolve) => answers.push(resolve)))

  const earlier = store.getState().refreshSessions()
  const latest = store.getState().refreshSessions()
  await Promise.resolve()
  answers[1]!(onePage(NEWEST_FIRST))
  await latest
  answers[0]!(onePage([]))
  await earlier

  expect(store.getState().listed).toEqual(NEWEST_FIRST)
})

test("a search that matches nothing says so, within the picked project", async () => {
  const { store, fetched } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))
  store.setState({ project: APP })

  await store.getState().searchSessions(` ${UNMATCHED} `)

  expect(fetched).toEqual([`${SEARCH_PATH}?${new URLSearchParams({ q: UNMATCHED, project: APP })}`])
  expect(store.getState().search).toEqual({ words: UNMATCHED, matches: [], error: null })
  expect(sessionList(store)).toContain(noMatches(UNMATCHED))
})

test("a search the server cannot answer says why", async () => {
  const { store } = sessionsStore(() => new Response(SEARCH_FAILED, { status: SERVER_ERROR }), async () => onePage([]))

  await store.getState().searchSessions(UNMATCHED)

  expect(store.getState().search?.error).toBe(SEARCH_FAILED)
  expect(sessionList(store)).toContain(SEARCH_FAILED)
})

test("a search's matches show under their own label, and clearing it lists again", async () => {
  const { store } = sessionsStore(answering([APP], [MATCH]), async () => onePage(NEWEST_FIRST))
  await store.getState().refreshSessions()
  const container = mount(store, <SessionList />)
  expect(container.querySelector(GROUP_LABEL)?.textContent).toBe(SESSIONS_LABEL)

  await act(() => store.getState().searchSessions("build"))
  expect(container.querySelector(GROUP_LABEL)?.textContent).toBe(SEARCH_LABEL)
  expect(container.querySelector("mark")?.textContent).toBe("build")
  act(() => store.getState().clearSearch())

  expect(store.getState().search).toBeNull()
  expect(container.querySelector(GROUP_LABEL)?.textContent).toBe(SESSIONS_LABEL)
  expect(rowIds(container)).toEqual(NEWEST_FIRST.map((session) => session.id))
})

test("clicking a listed session or a search match opens it in the directory it runs in", async () => {
  const { store } = sessionsStore(answering([DOCS, APP], [MATCH]), async () => onePage(NEWEST_FIRST))
  const open = mock((_session: Pick<ListedSession, "id" | "cwd" | "title">) => undefined)
  await store.getState().refreshSessions()
  store.setState({ open })
  const container = mount(store, <SessionList />)

  click(container.querySelector(`${SESSION_ROW}[data-session-id="s3"]`))
  await act(() => store.getState().searchSessions("build"))
  click(container.querySelector(MATCH_ROW))

  expect(open.mock.calls).toEqual([[NEWEST_FIRST[0]!], [{ id: MATCH.id, cwd: APP, title: MATCH.title }]])
})

test("a page that holds none of the project's sessions still offers the next one", async () => {
  const { store } = sessionsStore(heldAnswer, async () => ({ sessions: [], nextCursor: String(PAGE) }))

  await store.getState().refreshSessions()
  const markup = sessionList(store)

  expect(markup).toContain(SHOW_MORE)
  expect(markup).not.toContain(NO_SESSIONS)
})
