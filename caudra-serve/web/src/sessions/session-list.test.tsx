import { afterEach, expect, mock, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { SidebarProvider } from "@/components/ui/sidebar"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { undoHistory } from "@/lib/undo"
import { PLACE_SEPARATOR, type Project, type SessionGroup } from "@/projects/api"
import {
  heldPath,
  searchPath,
  type ListedSession,
  type SessionMatch,
  type SessionPage,
} from "@/sessions/api"
import { ATTENTION_LABELS } from "@/sessions/organization"
import {
  INDEXING,
  NO_SESSIONS,
  noMatches,
  SEARCH_LABEL,
  SessionList,
  SHOW_MORE,
} from "@/sessions/session-list"
import { IN_TERMINAL, STOPPING, subagentsLabel } from "@/status/session-status"
import type { SessionStatus } from "@/events/stream"
import { createAppStore, SESSIONS_SETTLE_MS, StoreContext, type AppStore } from "@/store"

const HELD_PATH = heldPath()
const SEARCH_PATH = searchPath()

const APP = "/work/app"
const DOCS = "/work/docs"
/** Saved through a link to `APP`, which the server groups under it. */
const LINKED_APP = "/links/app"
const APP_GROUP: SessionGroup = { root: APP, sessions: "/api/n/self/worktrees/app/sessions" }
const ORIGIN = "http://serve.test"
/** One session in each of the three directories the group holds. */
const SHOWN_GROUPED = 3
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
const OTHER_NODE = nodeIdSchema.parse("o".repeat(43))

const listedIn = (id: string, cwd: string): ListedSession => ({
  id,
  cwd,
  title: null,
  name: `session ${id}`,
})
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

type Answer = (path: string, init?: RequestInit) => Response
type ListSessions = (cursor?: string) => Promise<SessionPage>
type SetTimeout = (run: () => void, ms: number) => () => void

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

function sessionsStore(answer: Answer, listSessions: ListSessions, setTimeout: SetTimeout = () => () => undefined) {
  const fetched: string[] = []
  const store = createAppStore({
    fetch: (async (path: string, init?: RequestInit) => {
      fetched.push(path)
      return answer(path, init)
    }) as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout,
  })
  store.setState({ listSessions })
  return { store, fetched }
}

function answering(matches: SessionMatch[] = []): Answer {
  return (path) =>
    Response.json(path === HELD_PATH ? [{ id: "s2", pid: HOLDER_PID }] : { matches, indexing: false })
}

const heldAnswer = answering()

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

/** `count` sessions the server groups under `APP_GROUP`, at its root, in a
 * directory below it, and saved through a link to it, newest first, served
 * a page at a time from its sessions path. */
function groupedUnderApp(count: number) {
  const cwds = [APP, `${APP}/src`, LINKED_APP]
  const sessions = Array.from({ length: count }, (_, index) =>
    listedIn(`g${index}`, cwds[index % cwds.length]!)
  )
  const answer: Answer = (path) => {
    const url = new URL(path, ORIGIN)
    if (url.pathname !== APP_GROUP.sessions) {
      return Response.json([])
    }
    const start = Number(url.searchParams.get("cursor") ?? 0)
    const end = start + PAGE
    return Response.json({
      sessions: sessions.slice(start, end),
      nextCursor: end < sessions.length ? String(end) : null,
    })
  }
  return { sessions, answer }
}

/** Lets what the store fetched meanwhile land. */
async function landed() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

const rowIds = (container: HTMLElement) =>
  [...container.querySelectorAll(SESSION_ROW)].map((row) => row.getAttribute("data-session-id"))

test("sessions list newest first across projects and mark the held ones", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))

  await store.getState().refreshSessions()

  expect(store.getState().listed).toEqual(NEWEST_FIRST)
  expect(store.getState().held).toEqual({ s2: HOLDER_PID })
  const markup = sessionList(store)
  const rows = [...markup.matchAll(/data-session-id="([^"]+)" data-held="(true|false)"/g)].map(
    ([, id, held]) => [id, held]
  )
  expect(rows).toEqual([
    ["s3", "false"],
    ["s2", "true"],
    ["s1", "false"],
  ])
  expect(markup.split(IN_TERMINAL).length - 1).toBe(1)
  expect(markup).not.toContain(SHOW_MORE)
})

const statusOf = (session: string, state: SessionStatus["state"], more = 0): SessionStatus => ({
  session,
  state,
  holder: "server",
  subagents: [],
  more,
})
const sectionsOf = (container: HTMLElement) =>
  [...container.querySelectorAll("[data-section]")].map((section) => [
    section.getAttribute("data-section"),
    [...section.querySelectorAll(SESSION_ROW)].map((row) => row.getAttribute("data-session-id")),
  ])

test("what needs the user lists first, pins keep their place while they work, and working sessions list last", async () => {
  const rows = ["idle", "busy", "asks", "failed", "pin"].map((id) => listedIn(id, APP))
  const { store } = sessionsStore(heldAnswer, async () => onePage([...rows.slice(0, 4), { ...rows[4]!, pinned: true }]))
  await store.getState().refreshSessions()
  store.setState({
    statuses: {
      busy: statusOf("busy", "working"),
      asks: statusOf("asks", { blocked: "permission" }),
      failed: statusOf("failed", "error"),
      pin: statusOf("pin", "working"),
    },
  })

  const container = mount(store, <SessionList />)

  expect(sectionsOf(container)).toEqual([
    ["needs", ["asks", "failed"]],
    ["pinned", ["pin"]],
    ["recent", ["idle"]],
    ["working", ["busy"]],
  ])
})

test("the working shelf stays folded as the user left it", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("busy", APP)]))
  await store.getState().refreshSessions()
  store.setState({ statuses: { busy: statusOf("busy", "working") } })
  const shelf = (container: HTMLElement) => container.querySelector<HTMLDetailsElement>('details[data-section="working"]')!
  const first = mount(store, <SessionList />)
  expect(shelf(first).open).toBe(true)

  act(() => {
    shelf(first).open = false
    shelf(first).dispatchEvent(new Event("toggle"))
  })

  try {
    expect(shelf(mount(store, <SessionList />)).open).toBe(false)
  } finally {
    localStorage.clear()
  }
})

const WORKTREE = `${APP}/linked`
const PROJECTS: Project[] = [
  {
    id: "app",
    name: "App",
    root: APP,
    sessions: [],
    worktrees: [{ id: "linked", root: WORKTREE, branch: "feature", main: false, sessions: [] }],
  },
]
const SUBAGENTS = 2

test("a row says where its session works, what it does in a word, and how many subagents it runs", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("busy", `${WORKTREE}/src`), listedIn("ending", APP)]))
  await store.getState().refreshSessions()
  store.setState({
    projectTree: PROJECTS,
    statuses: {
      busy: statusOf("busy", "working", SUBAGENTS),
      ending: { ...statusOf("ending", "working"), stopping: true },
    },
  })

  const container = mount(store, <SessionList />)
  const row = (id: string) => container.querySelector(`${SESSION_ROW}[data-session-id="${id}"]`)!

  expect(row("busy").querySelector('[data-testid="session-place"]')?.textContent).toBe(`App${PLACE_SEPARATOR}feature`)
  expect(row("busy").querySelector('[data-testid="attention-pill"]')?.textContent).toBe(ATTENTION_LABELS.working)
  expect(row("busy").querySelector('[data-testid="subagent-count"]')?.textContent).toBe(subagentsLabel(SUBAGENTS))
  expect(row("ending").querySelector('[data-testid="session-place"]')?.textContent).toBe("App")
  expect(row("ending").querySelector('[data-testid="attention-pill"]')?.textContent).toBe(STOPPING)

  act(() => store.setState({ group: { root: WORKTREE, sessions: APP_GROUP.sessions } }))

  expect(row("busy").querySelector('[data-testid="session-place"]')).toBeNull()
  expect(row("ending").querySelector('[data-testid="session-place"]')?.textContent).toBe("App")
})

test("a session whose id an object's prototype answers to is not held", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn(PROTOTYPE_KEY, APP)]))

  await store.getState().refreshSessions()

  expect(sessionList(store)).toContain(`data-session-id="${PROTOTYPE_KEY}" data-held="false"`)
})

test("picking a row lists every session the server groups under it, below its root and through a link too", async () => {
  const { sessions, answer } = groupedUnderApp(SHOWN_GROUPED)
  const listSessions = mock(async (_cursor?: string) => onePage(NEWEST_FIRST))
  const { store, fetched } = sessionsStore(answer, listSessions)
  await store.getState().refreshSessions()

  store.getState().pickProject(APP_GROUP)
  await landed()

  expect(listSessions.mock.calls).toEqual([[undefined]])
  expect(fetched.filter((path) => path.startsWith(APP_GROUP.sessions))).toEqual([
    APP_GROUP.sessions,
  ])
  expect(store.getState().listed).toEqual(sessions)
  expect(new Set(sessions.map((session) => session.cwd))).toEqual(
    new Set([APP, `${APP}/src`, LINKED_APP])
  )
})

test("a row with more sessions than a page lists one page, and Show more adds the next of the same row", async () => {
  const { sessions, answer } = groupedUnderApp(PAST_A_PAGE)
  const listSessions = mock(async () => onePage(NEWEST_FIRST))
  const { store, fetched } = sessionsStore(answer, listSessions)
  store.setState({ group: APP_GROUP })
  await store.getState().refreshSessions()
  const container = mount(store, <SessionList />)
  expect(rowIds(container)).toEqual(sessions.slice(0, PAGE).map((session) => session.id))

  click(container.querySelector(SHOW_MORE_BUTTON))
  await landed()

  expect(listSessions).not.toHaveBeenCalled()
  const asked = fetched.filter((path) => path.startsWith(APP_GROUP.sessions))
  expect(asked).toEqual([
    APP_GROUP.sessions,
    `${APP_GROUP.sessions}?${new URLSearchParams({ cursor: String(PAGE) })}`,
  ])
  expect(rowIds(container)).toEqual(sessions.map((session) => session.id))
  expect(container.querySelector(SHOW_MORE_BUTTON)).toBeNull()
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

test("a burst of changes lists the sessions once it settles, and once more for a change told while that list was on its way", async () => {
  const timers: { ms: number; run: () => void }[] = []
  const answers: ((page: SessionPage) => void)[] = []
  const { store } = sessionsStore(
    heldAnswer,
    () => new Promise((resolve) => answers.push(resolve)),
    (run, ms) => {
      timers.push({ ms, run })
      return () => undefined
    }
  )
  store.setState({ listed: [] })

  store.getState().hearSessions(SELF_NODE)
  store.getState().hearSessions(SELF_NODE)
  store.getState().hearSessions(OTHER_NODE)
  expect(timers.map((timer) => timer.ms)).toEqual([SESSIONS_SETTLE_MS])
  timers[0]!.run()
  await landed()
  store.getState().hearSessions(SELF_NODE)
  timers[1]!.run()
  await landed()
  expect(answers).toHaveLength(1)
  answers[0]!(onePage(NEWEST_FIRST))
  await landed()

  expect(answers).toHaveLength(2)
})

test("a change a node tells while a row of another node is picked lists nothing", () => {
  const timers: (() => void)[] = []
  const { store } = sessionsStore(heldAnswer, async () => onePage([]), (run) => {
    timers.push(run)
    return () => undefined
  })
  store.setState({ group: { ...APP_GROUP, node: OTHER_NODE } })

  store.getState().hearSessions(SELF_NODE)

  expect(timers).toEqual([])
})

test("a search that matches nothing says so, within the picked project", async () => {
  const { store, fetched } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))
  store.setState({ group: APP_GROUP })

  await store.getState().searchSessions(` ${UNMATCHED} `)

  expect(fetched).toEqual([`${SEARCH_PATH}?${new URLSearchParams({ q: UNMATCHED, project: APP })}`])
  expect(store.getState().search).toEqual({ words: UNMATCHED, matches: [], indexing: false, error: null })
  expect(sessionList(store)).toContain(noMatches(UNMATCHED))
})

test("a search the index is still catching up for says so, and asks again until it has caught up", async () => {
  const answers = [{ matches: [], indexing: true }, { matches: [MATCH], indexing: false }]
  const { store, fetched } = sessionsStore(() => Response.json(answers.shift()), async () => onePage([]))
  const shown: string[] = []
  store.subscribe(({ search }) => {
    if (search?.matches?.length === 0) shown.push(sessionList(store))
  })

  await store.getState().searchSessions(UNMATCHED)

  expect(fetched).toEqual(Array(2).fill(`${SEARCH_PATH}?${new URLSearchParams({ q: UNMATCHED })}`))
  expect(shown.some((markup) => markup.includes(INDEXING))).toBe(true)
  expect(shown.some((markup) => markup.includes(noMatches(UNMATCHED)))).toBe(false)
  expect(store.getState().search).toEqual({ words: UNMATCHED, matches: [MATCH], indexing: false, error: null })
})

test("a search the server cannot answer says why", async () => {
  const { store } = sessionsStore(
    () => new Response(SEARCH_FAILED, { status: SERVER_ERROR }),
    async () => onePage([])
  )

  await store.getState().searchSessions(UNMATCHED)

  expect(store.getState().search?.error).toBe(SEARCH_FAILED)
  expect(sessionList(store)).toContain(SEARCH_FAILED)
})

test("a search's matches show under their own label, and clearing it lists again", async () => {
  const { store } = sessionsStore(answering([MATCH]), async () => onePage(NEWEST_FIRST))
  await store.getState().refreshSessions()
  const container = mount(store, <SessionList />)
  expect(container.querySelector(GROUP_LABEL)).toBeNull()

  await act(() => store.getState().searchSessions("build"))
  expect(container.querySelector(GROUP_LABEL)?.textContent).toBe(SEARCH_LABEL)
  expect(container.querySelector("mark")?.textContent).toBe("build")
  act(() => store.getState().clearSearch())

  expect(store.getState().search).toBeNull()
  expect(container.querySelector(GROUP_LABEL)).toBeNull()
  expect(rowIds(container)).toEqual(["s3", "s2", "s1"])
})

test("clicking a listed session or a search match opens it in the directory it runs in", async () => {
  const { store } = sessionsStore(answering([MATCH]), async () => onePage(NEWEST_FIRST))
  const open = mock((_session: Parameters<ReturnType<AppStore["getState"]>["open"]>[0]) => undefined)
  await store.getState().refreshSessions()
  store.setState({ open })
  const container = mount(store, <SessionList />)

  click(container.querySelector(`${SESSION_ROW}[data-session-id="s3"]`))
  await act(() => store.getState().searchSessions("build"))
  click(container.querySelector(MATCH_ROW))

  expect(open.mock.calls).toEqual([
    [NEWEST_FIRST[0]!],
    [{ id: MATCH.id, cwd: APP, title: MATCH.title }],
  ])
})

test("a page that holds none of the project's sessions still offers the next one", async () => {
  const { store } = sessionsStore(heldAnswer, async () => ({
    sessions: [],
    nextCursor: String(PAGE),
  }))

  await store.getState().refreshSessions()
  const markup = sessionList(store)

  expect(markup).toContain(SHOW_MORE)
  expect(markup).not.toContain(NO_SESSIONS)
})

test("a session that waits on the user lists under any picked row, and one no list showed is asked for once", async () => {
  const { answer } = groupedUnderApp(1)
  let everywhere = NEWEST_FIRST
  const listSessions = mock(async (_cursor?: string) => onePage(everywhere))
  const { store } = sessionsStore(answer, listSessions)
  await store.getState().refreshSessions()
  store.getState().pickProject(APP_GROUP)
  await landed()
  store.setState({
    statuses: { s3: statusOf("s3", { blocked: "permission" }), s1: statusOf("s1", "working") },
  })

  const container = mount(store, <SessionList />)

  expect(sectionsOf(container)).toEqual([
    ["needs", ["s3"]],
    ["recent", ["g0"]],
  ])
  expect(listSessions).toHaveBeenCalledTimes(1)

  everywhere = [listedIn("fresh", DOCS), ...NEWEST_FIRST]
  act(() => store.setState({ statuses: { ...store.getState().statuses, fresh: statusOf("fresh", "error") } }))
  await landed()
  act(() => store.setState({ statuses: { ...store.getState().statuses, fresh: statusOf("fresh", { blocked: "question" }) } }))
  await landed()

  expect(sectionsOf(container)[0]).toEqual(["needs", ["s3", "fresh"]])
  expect(listSessions).toHaveBeenCalledTimes(2)
})

test("the button on a row archives its session at once, and the change can be undone", async () => {
  const changes: unknown[] = []
  const { store } = sessionsStore(
    (_path, init) => {
      if (init?.method !== "PATCH") return Response.json([])
      const change = JSON.parse(String(init.body)) as { archived: boolean }
      changes.push(change)
      return Response.json({ id: "s2", pinned: false, pinOrder: null, archivedAt: change.archived ? 1 : null })
    },
    async () => onePage(NEWEST_FIRST)
  )
  await store.getState().refreshSessions()
  const container = mount(store, <SessionList />)

  click(container.querySelector('[data-session-id="s2"]')!.closest("li")!.querySelector('[data-testid="archive-session"]'))
  await landed()

  expect(rowIds(container)).toEqual(["s3", "s1"])
  expect(changes).toEqual([{ archived: true }])

  await act(() => undoHistory.undo())

  expect(rowIds(container)).toContain("s2")
})
