import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { FILTERS, FilterDisclosure, RESET_FILTERS } from "#web/components/surfaces/filter-disclosure"
import { Notice } from "#web/components/surfaces/notice"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const CRITERION = "Working now"
const RETRY = "Retry"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render(node: React.ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(node))
}

const button = (name: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((element) => element.textContent === name || element.getAttribute("aria-label") === name)

function renderFilters(active: number, onReset = () => undefined) {
  render(<FilterDisclosure active={active} onReset={onReset}><button type="button">{CRITERION}</button></FilterDisclosure>)
  return document.querySelector<HTMLButtonElement>('[aria-haspopup="dialog"]')!
}

test.each([[0, FILTERS], [2, `${FILTERS} (2)`]])("with %i filters on, the trigger is named %s", (active, name) => {
  const trigger = renderFilters(active)

  expect(trigger.getAttribute("aria-label")).toBe(name)
})

test("the criteria stay hidden until the trigger opens them", async () => {
  const trigger = renderFilters(1)
  expect(button(CRITERION)).toBeUndefined()

  await act(async () => trigger.click())

  expect(button(CRITERION)).toBeDefined()
})

test("Escape closes the criteria", async () => {
  const trigger = renderFilters(1)
  await act(async () => trigger.click())

  await act(async () => void document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))

  expect(button(CRITERION)).toBeUndefined()
})

test.each([[0, false], [3, true]])("with %i filters on, Reset runs: %p", async (active, runs) => {
  const reset = mock(() => undefined)
  const trigger = renderFilters(active, reset)
  await act(async () => trigger.click())

  act(() => button(RESET_FILTERS)!.click())

  expect(reset).toHaveBeenCalledTimes(runs ? 1 : 0)
})

test("a notice's action sits beside its text and runs", () => {
  const retry = mock(() => undefined)
  render(<Notice tone="danger" role="alert" action={<button type="button" onClick={retry}>{RETRY}</button>}>Could not load.</Notice>)

  act(() => button(RETRY)!.click())

  expect(document.querySelector('[role="alert"]')!.textContent).toBe("Could not load.")
  expect(retry).toHaveBeenCalledTimes(1)
})
