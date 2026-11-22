import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { EXPORT, FILTER_BY_LABEL, FILTER_CARDS, FilterBar, SHOW_ARCHIVED, WORKING_NOW } from "#web/board/board-tab"
import { FILTERS, filtersLabel, RESET_FILTERS } from "#web/components/surfaces/filter-disclosure"
import { appRouter } from "#web/router"
import type { Board, BoardCard } from "@/board/api"
import { NO_FILTER, type BoardFilter } from "#web/board/model"
import type { Worktree } from "@/projects/api"
import { createAppStore, StoreContext } from "@/store"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const LABEL = "safari"
const QUERY = "login"
const TREE: Worktree = { id: "app", root: "/work/app", branch: "main", main: true, sessions: [] }
const CARD: BoardCard = {
  id: "card", lane: "todo", title: "Fix login", description: "", labels: [LABEL], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [],
}
const BOARD: Board = { repository: "app", clock: 1, lanes: [{ id: "todo", name: "Todo", done: false }], cards: [CARD] }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function renderBar(filter: BoardFilter) {
  const setFilter = mock((_: BoardFilter) => undefined)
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
        <FilterBar board={BOARD} tree={TREE} filter={filter} setFilter={setFilter} working={() => false} />
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  return setFilter
}

const named = (name: string) => [...document.querySelectorAll<HTMLElement>("button, input, [role=group]")]
  .find(element => element.getAttribute("aria-label") === name || element.textContent === name)
const filtersButton = () => document.querySelector<HTMLButtonElement>('[data-testid="board-filters"]')!

async function openFilters() {
  await act(async () => filtersButton().click())
}

test("the search and Export stay shown while the criteria wait behind Filters", async () => {
  await renderBar(NO_FILTER)

  expect(named(FILTER_CARDS)).toBeDefined()
  expect(named(EXPORT)).toBeDefined()
  expect(filtersButton().getAttribute("aria-label")).toBe(FILTERS)
  expect(named(WORKING_NOW)).toBeUndefined()
  expect(named(SHOW_ARCHIVED)).toBeUndefined()

  await openFilters()

  expect(named(WORKING_NOW)).toBeDefined()
  expect(named(SHOW_ARCHIVED)).toBeDefined()
  expect(named(FILTER_BY_LABEL)).toBeDefined()
})

test("Filters counts the criteria on, not the search", async () => {
  await renderBar({ ...NO_FILTER, query: QUERY, labels: [LABEL], working: true, archived: true })

  expect(filtersButton().getAttribute("aria-label")).toBe(filtersLabel(3))
})

test("a label toggles from inside Filters", async () => {
  const setFilter = await renderBar(NO_FILTER)
  await openFilters()

  await act(async () => named(FILTER_BY_LABEL)!.querySelector("button")!.click())

  expect(setFilter).toHaveBeenLastCalledWith({ ...NO_FILTER, labels: [LABEL] })
})

test("Reset clears the criteria and keeps the search", async () => {
  const setFilter = await renderBar({ ...NO_FILTER, query: QUERY, labels: [LABEL], archived: true })
  await openFilters()

  await act(async () => named(RESET_FILTERS)!.click())

  expect(setFilter).toHaveBeenLastCalledWith({ ...NO_FILTER, query: QUERY })
})
