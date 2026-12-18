import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BoardCard, BoardLane } from "@/board/api"
import { LaneColumn, START_IN_NEW_WORKTREE, START_SESSION, type BoardActions } from "./lane"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const LANE: BoardLane = { id: "todo", name: "Todo", done: false }
const CARD: BoardCard = {
  id: "card", lane: LANE.id, title: "Fix login", description: "", labels: [], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [],
}
const NOTHING_SELECTED: ReadonlySet<string> = new Set()
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test.each([
  [START_SESSION, false],
  [START_IN_NEW_WORKTREE, true],
])("the card menu's %s starts from the card, in a new worktree only when asked", (item, fresh) => {
  const startSession = mock((_card: BoardCard, _fresh: boolean) => undefined)
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(<LaneColumn lane={LANE} lanes={[LANE]} cards={[CARD]} actions={{ startSession } as unknown as BoardActions}
    dragged={() => null} startDrag={() => undefined} working={() => false} selected={NOTHING_SELECTED} />))

  act(() => document.querySelector<HTMLButtonElement>(`[aria-label="Card actions for ${CARD.title}"]`)!.click())
  act(() => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(element => element.textContent === item)!.click())

  expect(startSession.mock.calls).toEqual([[CARD, fresh]])
})
