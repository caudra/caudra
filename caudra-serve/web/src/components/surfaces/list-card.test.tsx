import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { MonitorIcon } from "lucide-react"

import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const MENU = "Actions for Laptop"
const TITLE = "Laptop"
const DETAILS = "Details…"
const REMOVE = "Remove"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render(actions: RowAction[], onOpen?: () => void) {
  const container = document.body.appendChild(document.createElement("ul"))
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<ListCard icon={MonitorIcon} title={TITLE} onOpen={onOpen} menu={<RowMenu label={MENU} actions={actions} />} />))
  return container.querySelector<HTMLButtonElement>(`[aria-label="${MENU}"]`)!
}

const items = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
const press = (element: HTMLElement, key: string) => element.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }))

test.each(["Enter", " ", "ArrowDown"])("%s on the menu button opens the row's actions", async (key) => {
  const trigger = render([{ label: DETAILS, onSelect: () => undefined }, { label: REMOVE, onSelect: () => undefined, destructive: true }])

  await act(async () => void press(trigger, key))

  expect(items().map((item) => item.textContent)).toEqual([DETAILS, REMOVE])
  expect(items()[1].dataset.variant).toBe("destructive")
})

test("choosing an action runs it and closes the menu", async () => {
  const remove = mock(() => undefined)
  const trigger = render([{ label: REMOVE, onSelect: remove, testId: "remove" }])

  await act(async () => void press(trigger, "ArrowDown"))
  act(() => document.querySelector<HTMLElement>('[data-testid="remove"]')!.click())

  expect(remove).toHaveBeenCalledTimes(1)
  expect(items()).toEqual([])
})

test("a disabled action stays in the menu but does not run", async () => {
  const remove = mock(() => undefined)
  const trigger = render([{ label: REMOVE, onSelect: remove, disabled: true }])

  await act(async () => void press(trigger, "ArrowDown"))
  act(() => items()[0].click())

  expect(items()[0].dataset.disabled).toBe("")
  expect(remove).not.toHaveBeenCalled()
})

test("pressing the title opens the row's details", () => {
  const open = mock(() => undefined)
  render([], open)

  act(() => [...document.querySelectorAll("button")].find((button) => button.textContent === TITLE)!.click())

  expect(open).toHaveBeenCalledTimes(1)
})
