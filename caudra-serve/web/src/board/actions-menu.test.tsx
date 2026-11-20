import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { DropdownMenuItem } from "#web/components/ui/dropdown-menu"
import { ActionsMenu } from "./actions-menu"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const LABEL = "Card actions for Fix the build"
const ITEM = "Open"
const TRIGGER = '[data-slot="dropdown-menu-trigger"]'
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render(select = () => undefined) {
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<ActionsMenu label={LABEL}><DropdownMenuItem onSelect={select}>{ITEM}</DropdownMenuItem></ActionsMenu>))
  return () => container.querySelector<HTMLButtonElement>(`[aria-label="${LABEL}"]`)!
}

const items = () => [...document.querySelectorAll('[role="menuitem"]')].map(item => item.textContent)

test("a closed menu renders its button without the menu", () => {
  const button = render()

  expect(button()).not.toBeNull()
  expect(document.querySelector(TRIGGER)).toBeNull()
  expect(items()).toEqual([])
})

test("a mouse reaching the button mounts the menu under it before it is pressed", () => {
  const button = render()

  act(() => void button().dispatchEvent(new PointerEvent("pointerover", { pointerType: "mouse", bubbles: true })))

  expect(document.querySelector(TRIGGER) === button()).toBe(true)
  expect(items()).toEqual([])
})

test.each([
  ["a click", (button: HTMLButtonElement) => button.click()],
  ["the down arrow", (button: HTMLButtonElement) => button.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }))],
])("%s opens the menu at once, and its items act", (_, open) => {
  const select = mock(() => undefined)
  const button = render(select)

  act(() => void open(button()))
  expect(items()).toEqual([ITEM])
  act(() => (document.querySelector('[role="menuitem"]') as HTMLElement).click())

  expect(select).toHaveBeenCalledTimes(1)
})
