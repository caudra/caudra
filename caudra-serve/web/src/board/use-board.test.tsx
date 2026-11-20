import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { NamedCards } from "@/board/api"
import { SELF_NODE } from "@/lib/node"
import { boardKey } from "@/store/status"
import { quietStore, seated } from "#web/test/seat"
import { useNamedCards } from "./use-board"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const REPOSITORY = "repo"
const CARDS: NamedCards = { repository: REPOSITORY, clock: 1, cards: [{ id: "card", title: "Card" }] }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function probe(read: () => Promise<NamedCards>) {
  const store = quietStore()
  const shown: (NamedCards | null)[] = []
  function Probe() {
    shown.push(useNamedCards(read, SELF_NODE))
    return null
  }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  return { store, shown, render: () => root.render(seated(<Probe />, store)) }
}

test("a board read again that changed nothing renders nothing", async () => {
  const read = mock(async () => structuredClone(CARDS))
  const { store, shown, render } = probe(read)
  await act(async () => render())
  const renders = shown.length

  await act(async () => store.setState({ statusLive: !store.getState().statusLive }))

  expect(read).toHaveBeenCalledTimes(2)
  expect(shown).toHaveLength(renders + 1)
  expect(shown.at(-1)).toBe(shown[renders - 1]!)
})

test("a later clock the stream tells of reads the board again once", async () => {
  const replies = [CARDS, { ...CARDS, clock: 2, cards: [] }]
  const read = mock(async () => structuredClone(replies[read.mock.calls.length - 1] ?? replies.at(-1)!))
  const { store, shown, render } = probe(read)
  await act(async () => render())

  await act(async () => store.setState({ boardClocks: { [boardKey(SELF_NODE, REPOSITORY)]: 2 } }))

  expect(read).toHaveBeenCalledTimes(2)
  expect(shown.at(-1)).toEqual(replies[1]!)
})
