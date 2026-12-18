import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CardLinks, COLLAPSED_COMMITS, commitsLabel, SHOW_FEWER, showAll } from "#web/board/card-links"
import { START_IN_NEW_WORKTREE, START_SESSION } from "#web/board/lane"
import { appRouter } from "#web/router"
import type { BoardApi, BoardCard, CardCommit } from "@/board/api"
import type { Worktree } from "@/projects/api"
import { createAppStore, StoreContext } from "@/store"
import type { workbenchClient } from "@/workbench/client"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const BUSY_SESSION = "busy"
const QUIET_SESSION = "quiet"
const BUSY_COMMITS = COLLAPSED_COMMITS + 2
const TREE: Worktree = { id: "app", root: "/work/app", branch: "main", main: true, sessions: [] }
const CARD: BoardCard = {
  id: "card", lane: "todo", title: "Fix login", description: "", labels: [], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [],
}
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function made(index: number, session: string): CardCommit {
  return { commit: index.toString(16).padStart(40, "0"), session, title: session, cwd: TREE.root }
}

async function renderLinks(commits: CardCommit[], start: (fresh: boolean) => void = () => undefined) {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: flush => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <CardLinks card={CARD} commits={commits} api={{} as BoardApi} client={{} as ReturnType<typeof workbenchClient>} tree={TREE}
          apply={() => undefined} start={start} leave={() => undefined} />
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
}

const buttons = () => [...document.querySelectorAll<HTMLButtonElement>("button")]
const named = (name: string) => buttons().find(button => button.getAttribute("aria-label") === name || button.textContent === name)
const commitButtons = () => buttons().filter(button => button.getAttribute("aria-label")?.startsWith("Open commit "))

test("many commits group by session, each collapsed to its count", async () => {
  const busy = Array.from({ length: BUSY_COMMITS }, (_, index) => made(index, BUSY_SESSION))
  await renderLinks([...busy, made(BUSY_COMMITS, QUIET_SESSION)])

  expect(document.body.textContent).toContain(commitsLabel(BUSY_COMMITS))
  expect(document.body.textContent).toContain(commitsLabel(1))
  expect(commitButtons()).toHaveLength(0)

  await act(async () => named(`Commits of ${BUSY_SESSION}`)!.click())
  expect(commitButtons()).toHaveLength(COLLAPSED_COMMITS)

  await act(async () => named(showAll(BUSY_COMMITS, "commits"))!.click())
  expect(commitButtons()).toHaveLength(BUSY_COMMITS)

  await act(async () => named(SHOW_FEWER)!.click())
  expect(commitButtons()).toHaveLength(COLLAPSED_COMMITS)
})

test.each([
  [START_SESSION, false],
  [START_IN_NEW_WORKTREE, true],
])("%s starts from the card, in a new worktree only when asked", async (name, fresh) => {
  const start = mock((_fresh: boolean) => undefined)
  await renderLinks([], start)

  await act(async () => named(name)!.click())

  expect(start.mock.calls).toEqual([[fresh]])
})

test("a few commits show at once", async () => {
  await renderLinks([made(1, BUSY_SESSION), made(2, QUIET_SESSION)])

  expect(commitButtons()).toHaveLength(2)
  expect(named(`Commits of ${BUSY_SESSION}`)!.getAttribute("aria-expanded")).toBe("true")
})
