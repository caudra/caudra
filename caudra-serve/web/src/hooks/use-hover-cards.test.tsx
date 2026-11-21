import { afterEach, expect, test } from "bun:test"
import { act, memo } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HoverCardsContext, useHoverCard, useHoverCards, type HoverCards } from "#web/hooks/use-hover-cards"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const IDS = ["a", "b", "c", "d"]
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** A list of rows sharing one hover card, counting how often each row draws. */
function mountList() {
  const draws: Record<string, number> = {}
  let shared: HoverCards | undefined
  const Row = memo(function Row({ id }: { id: string }) {
    const [open] = useHoverCard(id)
    draws[id] = (draws[id] ?? 0) + 1
    return <li data-open={open}>{id}</li>
  })
  function List() {
    const { cards } = useHoverCards()
    shared = cards
    return <HoverCardsContext.Provider value={cards}><ul>{IDS.map(id => <Row key={id} id={id} />)}</ul></HoverCardsContext.Provider>
  }
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<List />))
  const open = () => [...container.querySelectorAll('li[data-open="true"]')].map(row => row.textContent)
  return { cards: shared!, draws, open }
}

test("a hover card moving between rows draws only the rows it leaves and reaches", () => {
  const { cards, draws, open } = mountList()
  for (const id of IDS) draws[id] = 0

  act(() => cards.cardFor("b")(true))
  expect(open()).toEqual(["b"])
  act(() => cards.cardFor("c")(true))
  expect(open()).toEqual(["c"])
  act(() => cards.cardFor("b")(false))
  expect(open()).toEqual(["c"])
  act(() => cards.close())

  expect(open()).toEqual([])
  expect(draws).toEqual({ a: 0, b: 2, c: 2, d: 0 })
})
