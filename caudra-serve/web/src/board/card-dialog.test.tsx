import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SAVE } from "#web/center/close-tabs"
import { CardDialog, SAVE_CHANGES } from "#web/board/card-dialog"
import { START_IN_NEW_WORKTREE } from "#web/board/lane"
import { appRouter } from "#web/router"
import type { Board, BoardApi, BoardCard } from "@/board/api"
import type { Worktree } from "@/projects/api"
import { createAppStore, StoreContext } from "@/store"
import type { workbenchClient } from "@/workbench/client"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const EDITED = "Fix login on Safari"
const TREE: Worktree = { id: "app", root: "/work/app", branch: "main", main: true, sessions: [] }
const CARD: BoardCard = {
  id: "card", lane: "todo", title: "Fix login", description: "", labels: [], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [],
}
const SAVED: BoardCard = { ...CARD, title: EDITED, revision: 2 }
const BOARD: Board = { repository: "/work/app/.git", clock: 1, lanes: [{ id: "todo", name: "Todo", done: false }], cards: [CARD] }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function renderDialog(start: (card: BoardCard, fresh: boolean) => void) {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: flush => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const updateCard = mock(async () => ({ ...BOARD, clock: 2, cards: [SAVED] }))
  const api = { updateCard, cardCommits: async () => [] } as unknown as BoardApi
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <CardDialog card={CARD} board={BOARD} api={api} client={{} as ReturnType<typeof workbenchClient>} tree={TREE}
          apply={() => undefined} remove={() => undefined} start={start} close={() => undefined} />
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  return updateCard
}

const button = (name: string, within: ParentNode) => [...within.querySelectorAll<HTMLButtonElement>("button")].find(item => item.textContent === name)
const asking = () => [...document.querySelectorAll('[role="dialog"]')].find(dialog => dialog.textContent?.includes(SAVE_CHANGES))

test("starting in a new worktree from an edited card saves it first and starts from the saved card", async () => {
  const start = mock((_card: BoardCard, _fresh: boolean) => undefined)
  const updateCard = await renderDialog(start)
  const title = document.querySelector<HTMLInputElement>('input[aria-label="Title"]')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(title, EDITED)
    title.dispatchEvent(new Event("input", { bubbles: true }))
  })

  await act(async () => button(START_IN_NEW_WORKTREE, document)!.click())
  expect(start).not.toHaveBeenCalled()
  await act(async () => button(SAVE, asking()!)!.click())

  expect(updateCard).toHaveBeenCalledTimes(1)
  expect(start.mock.calls).toEqual([[SAVED, true]])
})
