import { afterEach, expect, jest, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HOVER_DELAY_MS } from "#web/hooks/use-hover"
import { Action } from "./parts"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const LABEL = "Open File src/main.rs"
const REASON = "Not in the working tree"
const TRIGGER = '[data-slot="tooltip-trigger"]'
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  jest.useRealTimers()
})

function render(reason: string | null = null, click = () => undefined) {
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<TooltipProvider><Action label={LABEL} reason={reason} onClick={click}>+</Action></TooltipProvider>))
  return () => container.querySelector<HTMLButtonElement>(`[aria-label="${LABEL}"]`)!
}

const tooltip = () => document.querySelector('[role="tooltip"]')?.textContent ?? null

test("an action no one reached renders its button without the tooltip", () => {
  const button = render()

  expect(button()).not.toBeNull()
  expect(document.querySelector(TRIGGER)).toBeNull()
})

test("an action waits for a sustained hover and cancels on leave or loss of window focus", async () => {
  jest.useFakeTimers()
  const click = mock(() => undefined)
  const button = render(null, click)

  await act(async () => void button().parentElement!.dispatchEvent(new PointerEvent("pointerover", { pointerType: "mouse", bubbles: true })))
  expect(document.querySelector(TRIGGER)).toBeNull()
  const point = (type: string) => act(() => void button().dispatchEvent(new PointerEvent(type, { pointerType: "mouse", bubbles: true })))
  point("pointermove")
  act(() => jest.advanceTimersByTime(HOVER_DELAY_MS - 1))
  expect(tooltip()).toBeNull()
  point("pointerout")
  act(() => jest.advanceTimersByTime(HOVER_DELAY_MS))
  expect(tooltip()).toBeNull()
  point("pointerover")
  window.dispatchEvent(new Event("blur"))
  act(() => jest.advanceTimersByTime(HOVER_DELAY_MS))
  expect(tooltip()).toBeNull()
  point("pointerout")
  point("pointerover")
  await act(async () => jest.advanceTimersByTime(HOVER_DELAY_MS))
  expect(document.querySelector(TRIGGER)).toBe(button().parentElement)
  expect(tooltip()).toContain(LABEL)
  act(() => button().click())

  expect(click).toHaveBeenCalledTimes(1)
})

test.each<[string, string | null, (button: HTMLButtonElement) => HTMLElement, string]>([
  ["its button", null, button => button, LABEL],
  ["the wrapper of a disabled one", REASON, button => button.parentElement!, REASON],
])("the keyboard focusing %s shows the tooltip and keeps the focus there", async (_, reason, target, text) => {
  const button = render(reason)

  await act(async () => target(button()).focus())

  expect(tooltip()).toContain(text)
  expect(document.activeElement).toBe(target(button()))
})

test("a tap that focuses the action mounts no tooltip", () => {
  const button = render()

  act(() => {
    button().dispatchEvent(new PointerEvent("pointerdown", { pointerType: "touch", bubbles: true }))
    button().focus()
  })

  expect(document.querySelector(TRIGGER)).toBeNull()
  expect(document.activeElement).toBe(button())
})
