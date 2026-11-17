import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import type { RowFacts } from "@/chat/count-facts"
import { detailsLabel, DETAILS_TITLE, RowDetails, useRowDetailsKey, type DetailsPlacement } from "@/chat/row-details"

const ROW = "Read notes.md"
const FACTS: RowFacts = { facts: [{ label: "Tool", value: "file_read" }] }
const NOTHING: RowFacts = { facts: [], notes: [] }
const PANEL = '[data-testid="row-details-panel"]'
const SHIFT_F10: KeyboardEventInit = { key: "F10", shiftKey: true }

function Row({ details }: { details: RowFacts }) {
  const key = useRowDetailsKey(details)
  return (
    <section {...key.row}>
      <button type="button">{ROW}</button>
      <RowDetails {...details} label={ROW} placement="gutter" {...key.control} />
    </section>
  )
}

let root: Root | null = null

async function mount(details: RowFacts): Promise<HTMLElement> {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root!.render(<Row details={details} />))
  return container
}

async function dispatched(target: Element, event: Event): Promise<boolean> {
  await act(async () => target.dispatchEvent(event))
  return event.defaultPrevented
}

const press = (target: Element, init: KeyboardEventInit) => dispatched(target, new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }))
const menu = (target: Element) => dispatched(target, new MouseEvent("contextmenu", { bubbles: true, cancelable: true }))
const pointerDown = (target: Element) => dispatched(target, new PointerEvent("pointerdown", { bubbles: true, button: 2, pointerType: "mouse" }))

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

describe("a row's details", () => {
  test("a row with nothing to say draws no ⋮", () => {
    expect(renderToStaticMarkup(<RowDetails {...NOTHING} label={ROW} placement="trailing" />)).toBe("")
  })

  test.each<[DetailsPlacement]>([["gutter"], ["trailing"]])("the %s ⋮ names its row and says it opens a dialog", (placement) => {
    const host = document.createElement("div")
    host.innerHTML = renderToStaticMarkup(<RowDetails {...FACTS} label={ROW} placement={placement} />)
    const trigger = host.querySelector<HTMLElement>('[data-testid="row-details"]')!

    expect({
      label: trigger.getAttribute("aria-label"),
      popup: trigger.getAttribute("aria-haspopup"),
      expanded: trigger.getAttribute("aria-expanded"),
      placement: trigger.dataset.placement,
    }).toEqual({ label: detailsLabel(ROW), popup: "dialog", expanded: "false", placement })
  })

  test.each<[string, KeyboardEventInit]>([
    ["Shift+F10", { key: "F10", shiftKey: true }],
    ["the context-menu key", { key: "ContextMenu" }],
  ])("%s on a focused control in the row opens its details instead of the browser's menu", async (_name, key) => {
    const container = await mount(FACTS)
    const prevented = await press(container.querySelector("button")!, key)
    const panel = document.querySelector(PANEL)

    expect(prevented).toBe(true)
    expect(panel?.textContent).toContain(DETAILS_TITLE)
    expect(panel?.getAttribute("role")).toBe("dialog")
    expect(container.querySelector('[data-testid="row-details"]')?.getAttribute("aria-expanded")).toBe("true")
  })

  test("F10 alone leaves the details closed", async () => {
    const container = await mount(FACTS)

    expect(await press(container.querySelector("button")!, { key: "F10" })).toBe(false)
    expect(document.querySelector(PANEL)).toBeNull()
  })

  test("a row with nothing to say leaves Shift+F10 to the browser", async () => {
    const container = await mount(NOTHING)

    expect(await press(container.querySelector("button")!, SHIFT_F10)).toBe(false)
    expect(document.querySelector(PANEL)).toBeNull()
  })

  test.each<[string, (row: Element, panel: () => Element) => Promise<boolean[]>, boolean[]]>([
    ["the browser's menu that follows the key, at the open details, is held back", async (row, panel) => [await press(row, SHIFT_F10), await menu(panel())], [true, true]],
    ["only the first menu after the key is held back", async (row) => [await press(row, SHIFT_F10), await menu(row), await menu(row)], [true, true, false]],
    ["a right click after the key opens the browser's menu", async (row) => [await press(row, SHIFT_F10), await pointerDown(row), await menu(row)], [true, false, false]],
    ["a right click alone opens the browser's menu", async (row) => [await pointerDown(row), await menu(row)], [false, false]],
  ])("%s", async (_name, steps, held) => {
    const container = await mount(FACTS)

    expect(await steps(container.querySelector("button")!, () => document.querySelector(PANEL)!)).toEqual(held)
  })

  test("Escape closes the details and gives focus back to the ⋮", async () => {
    const container = await mount(FACTS)
    const trigger = container.querySelector<HTMLElement>('[data-testid="row-details"]')!
    await press(container.querySelector("button")!, SHIFT_F10)
    const refocused = new Promise((resolve) => trigger.addEventListener("focus", resolve, { once: true }))
    await press(document.querySelector<HTMLElement>(PANEL)!, { key: "Escape" })
    await refocused

    expect(document.querySelector(PANEL)).toBeNull()
    expect(document.activeElement).toBe(trigger)
  })
})
