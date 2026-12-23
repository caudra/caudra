import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ContextMenuContent, ContextMenuItem } from "./context-menu"
import { LONG_PRESS_MS } from "#web/lib/long-press"
import { LazyContextMenu } from "./lazy-context-menu"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const ROW = "src/main.rs"
const ITEM = "Copy Path"
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render() {
  const container = document.body.appendChild(document.createElement("section")).appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<LazyContextMenu content={<ContextMenuContent><ContextMenuItem>{ITEM}</ContextMenuItem></ContextMenuContent>}>
    <div role="listitem" tabIndex={0}>{ROW}</div>
  </LazyContextMenu>))
  return container.querySelector<HTMLElement>('[role="listitem"]')!
}

const menu = () => document.querySelector('[role="menu"]')
const menuText = () => menu()?.textContent ?? null
const pointer = (type: string, pointerType: string) => new PointerEvent(type, { pointerType, bubbles: true })

test("a row no one opened a menu on mounts no menu", () => {
  const row = render()

  expect(document.querySelector('[data-slot="context-menu-trigger"]')).toBeNull()
  expect(row.hasAttribute("data-state")).toBe(false)
})

test("a right-click opens the menu and keeps the row's element", async () => {
  const row = render()

  await act(async () => void row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 10, clientY: 20 })))

  expect(menuText()).toContain(ITEM)
  expect(document.querySelector('[role="listitem"]')).toBe(row)
  expect(row.getAttribute("data-state")).toBe("open")
})

test("a right-click asks for no browser menu and reaches ancestors once", async () => {
  const row = render()
  const seen: boolean[] = []
  row.closest("section")!.addEventListener("contextmenu", event => seen.push(event.defaultPrevented))
  const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true })

  await act(async () => void row.dispatchEvent(event))

  expect(event.defaultPrevented).toBe(true)
  expect(seen).toEqual([true])
})

const rightClick = async (target: Element) => {
  const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true })
  await act(async () => void target.dispatchEvent(event))
  return event
}

test("a right-click inside the menu asks for no browser menu and keeps it open", async () => {
  await rightClick(render())

  expect((await rightClick(menu()!)).defaultPrevented).toBe(true)
  expect(document.querySelectorAll('[role="menu"]')).toHaveLength(1)
})

test("a long press opens the menu", async () => {
  jest.useFakeTimers()
  const row = render()

  act(() => void row.dispatchEvent(pointer("pointerdown", "touch")))
  await act(async () => jest.advanceTimersByTime(LONG_PRESS_MS))

  expect(menuText()).toContain(ITEM)
})

test.each(["pointerup", "pointermove", "pointercancel"])("a touch that ends with %s before the long press opens no menu", type => {
  jest.useFakeTimers()
  const row = render()

  act(() => {
    row.dispatchEvent(pointer("pointerdown", "touch"))
    row.dispatchEvent(pointer(type, "touch"))
  })
  act(() => jest.advanceTimersByTime(LONG_PRESS_MS))

  expect(menu()).toBeNull()
})

test("a row unmounted with no press pending clears no timer", () => {
  render()
  const cleared = spyOn(globalThis, "clearTimeout")

  act(() => mounted.splice(0).forEach(root => root.unmount()))

  expect(cleared).not.toHaveBeenCalled()
})

test("a long press pending when the row unmounts opens no menu", () => {
  jest.useFakeTimers()
  const row = render()

  act(() => void row.dispatchEvent(pointer("pointerdown", "touch")))
  act(() => mounted.splice(0).forEach(root => root.unmount()))
  act(() => jest.advanceTimersByTime(LONG_PRESS_MS))

  expect(menu()).toBeNull()
})

test("a mouse held down opens no menu", () => {
  jest.useFakeTimers()
  const row = render()

  act(() => void row.dispatchEvent(pointer("pointerdown", "mouse")))
  act(() => jest.advanceTimersByTime(LONG_PRESS_MS))

  expect(menu()).toBeNull()
})
