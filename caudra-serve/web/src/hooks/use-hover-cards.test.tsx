import { afterEach, expect, jest, spyOn, test } from "bun:test"
import { act, memo, useRef } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HoverCard, HoverCardContent, HoverCardTrigger } from "#web/components/ui/hover-card"
import { HoverCardsContext, useHeldCard, useHoverCard, useHoverCards, type HoverCards } from "#web/hooks/use-hover-cards"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const IDS = ["a", "b", "c", "d"]
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  jest.restoreAllMocks()
  jest.useRealTimers()
  Reflect.deleteProperty(document, "visibilityState")
})

/** A list of rows sharing one hover card, counting how often each row draws. */
function mountList() {
  const draws: Record<string, number> = {}
  const show: Record<string, (open: boolean) => void> = {}
  let shared: HoverCards | undefined
  const Row = memo(function Row({ id }: { id: string }) {
    const [open, setOpen] = useHoverCard()
    show[id] = setOpen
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
  return { cards: shared!, draws, open, show }
}

test("a hover card moving between rows draws only the rows it leaves and reaches", () => {
  const { cards, draws, open, show } = mountList()
  for (const id of IDS) draws[id] = 0

  act(() => show.b!(true))
  expect(open()).toEqual(["b"])
  act(() => show.c!(true))
  expect(open()).toEqual(["c"])
  act(() => show.b!(false))
  expect(open()).toEqual(["c"])
  act(() => cards.close())

  expect(open()).toEqual([])
  expect(draws).toEqual({ a: 0, b: 2, c: 2, d: 0 })
})

const DELAY_MS = 300

/** A list of rows whose cards open after `DELAY_MS`, each row dismissing its card on click. */
function mountCards() {
  function Row({ id }: { id: string }) {
    const [open, setOpen] = useHoverCard()
    const trigger = useRef<HTMLButtonElement>(null)
    const { hold, openChange, dismiss } = useHeldCard(trigger, open, setOpen)
    return (
      <HoverCard open={open} onOpenChange={openChange} openDelay={DELAY_MS} closeDelay={0}>
        <HoverCardTrigger asChild {...hold}>
          <button ref={trigger} data-row={id} onClick={dismiss}>{id}</button>
        </HoverCardTrigger>
        <HoverCardContent data-card={id}>{id}</HoverCardContent>
      </HoverCard>
    )
  }
  function List() {
    const { cards, list } = useHoverCards()
    return <HoverCardsContext.Provider value={cards}><div {...list}>{IDS.map(id => <Row key={id} id={id} />)}</div></HoverCardsContext.Provider>
  }
  jest.useFakeTimers()
  const outside = document.createElement("main")
  const container = document.createElement("div")
  document.body.append(outside, container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<List />))
  const row = (id: string) => container.querySelector<HTMLButtonElement>(`[data-row="${id}"]`)!
  const card = (id: string) => document.querySelector<HTMLElement>(`[data-card="${id}"]`)
  const pointer = (type: "pointerover" | "pointerout", target: Element, relatedTarget: Element) =>
    act(() => void target.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerType: "mouse", relatedTarget })))
  return {
    row,
    open: () => IDS.filter(id => row(id).dataset.state === "open"),
    enter: (id: string) => pointer("pointerover", row(id), outside),
    leave: (id: string) => pointer("pointerout", row(id), outside),
    intoCard: (id: string) => {
      pointer("pointerout", row(id), card(id)!)
      pointer("pointerover", card(id)!, row(id))
    },
    wait: () => act(() => jest.advanceTimersByTime(DELAY_MS)),
  }
}

test("a resting pointer opens its row's card, which stays open as the pointer moves into it", () => {
  const cards = mountCards()

  cards.enter("b")
  cards.wait()
  expect(cards.open()).toEqual(["b"])
  cards.intoCard("b")
  cards.wait()

  expect(cards.open()).toEqual(["b"])
})

test("a pointer that leaves before the delay ends opens no card", () => {
  const cards = mountCards()

  cards.enter("b")
  cards.leave("b")
  cards.wait()

  expect(cards.open()).toEqual([])
})

test("a window that loses focus before the delay ends opens no card", () => {
  const cards = mountCards()

  cards.enter("b")
  act(() => void window.dispatchEvent(new Event("blur")))
  cards.wait()

  expect(cards.open()).toEqual([])
})

test("a pointer resting on a row of a page without focus opens no card", () => {
  const cards = mountCards()
  spyOn(document, "hasFocus").mockReturnValue(false)

  cards.enter("b")
  cards.wait()

  expect(cards.open()).toEqual([])
})

test("a page hidden before the delay ends opens no card, and hiding closes an open one", () => {
  const cards = mountCards()
  cards.enter("a")
  cards.wait()
  cards.leave("a")
  cards.enter("b")

  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" })
  act(() => void document.dispatchEvent(new Event("visibilitychange")))
  expect(cards.open()).toEqual([])
  Reflect.deleteProperty(document, "visibilityState")
  cards.wait()

  expect(cards.open()).toEqual([])
})

test("a click before the delay ends opens no card until the pointer comes back", () => {
  const cards = mountCards()

  cards.enter("b")
  act(() => cards.row("b").click())
  cards.wait()
  expect(cards.open()).toEqual([])
  cards.leave("b")
  cards.enter("b")
  cards.wait()

  expect(cards.open()).toEqual(["b"])
})

test("keyboard focus opens its row's card, but the focus a returning window gives back opens none", () => {
  const cards = mountCards()

  act(() => cards.row("c").focus())
  cards.wait()
  expect(cards.open()).toEqual(["c"])
  act(() => void cards.row("c").dispatchEvent(new FocusEvent("focusout", { bubbles: true })))
  act(() => void window.dispatchEvent(new Event("blur")))
  expect(cards.open()).toEqual([])
  act(() => void cards.row("c").dispatchEvent(new FocusEvent("focusin", { bubbles: true })))
  cards.wait()

  expect(cards.open()).toEqual([])
})
