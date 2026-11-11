import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { DiffLayoutToggle, TOO_NARROW } from "./layout-toggle"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function toggle(split: boolean, fits: boolean) {
  const onSplit = mock((_split: boolean) => undefined)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<DiffLayoutToggle split={split} fits={fits} onSplit={onSplit} />))
  const option = (name: string) => [...container.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find(radio => radio.textContent === name)!
  return { group: container.querySelector('[role="radiogroup"]'), split: option("Split"), unified: option("Unified"), onSplit }
}

test.each([
  ["split where it fits", true, true, "Split"],
  ["unified by choice", false, true, "Unified"],
  ["unified where split does not fit", true, false, "Unified"],
])("the option checked is the layout shown: %s", async (_, split, fits, shown) => {
  const options = await toggle(split, fits)
  expect(options.group?.getAttribute("aria-label")).toBe("Diff layout")
  expect([options.split, options.unified].filter(option => option.getAttribute("aria-checked") === "true").map(option => option.textContent)).toEqual([shown])
})

test("split is disabled and says why where the pane is too narrow", async () => {
  const { split } = await toggle(true, false)
  expect(split.disabled).toBe(true)
  expect(split.title).toBe(TOO_NARROW)
})

test("choosing the other option sets the layout, and the checked one stays", async () => {
  const { split, unified, onSplit } = await toggle(true, true)
  await act(async () => split.click())
  expect(onSplit).not.toHaveBeenCalled()
  await act(async () => unified.click())
  expect(onSplit.mock.calls).toEqual([[false]])
})
