import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { treatPenHoverAsMouse } from "./pen-hover"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const ITEM = "Copy"
const cleanups: (() => void)[] = []
afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup()
  document.body.replaceChildren()
})

const install = () => cleanups.push(treatPenHoverAsMouse(window))
const pointer = (type: string, pointerType: string, bubbles = true) => new PointerEvent(type, { bubbles, pointerType, pointerId: 1, clientX: 4, clientY: 8 })

test.each([
  ["pointermove", "pen", "mouse"],
  ["pointerleave", "pen", "mouse"],
  ["pointermove", "touch", "touch"],
  ["pointerdown", "pen", "pen"],
])("a %s from a %s reaches listeners as a %s", (type, from, to) => {
  install()
  const element = document.body.appendChild(document.createElement("div"))
  const seen: string[] = []
  element.addEventListener(type, event => { seen.push((event as PointerEvent).pointerType) })

  element.dispatchEvent(pointer(type, from, type !== "pointerleave"))

  expect(seen).toEqual([to])
})

test("a pen hovering a menu item highlights it, as a mouse does", async () => {
  install()
  const container = document.body.appendChild(document.createElement("div"))
  const root: Root = createRoot(container)
  cleanups.unshift(() => act(() => root.unmount()))
  await act(async () => root.render(<DropdownMenu open><DropdownMenuTrigger>Menu</DropdownMenuTrigger><DropdownMenuContent><DropdownMenuItem>{ITEM}</DropdownMenuItem></DropdownMenuContent></DropdownMenu>))
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(element => element.textContent === ITEM)!

  await act(async () => { item.dispatchEvent(pointer("pointermove", "pen")) })

  expect(item.hasAttribute("data-highlighted")).toBe(true)
})
