import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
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

test("a mouse reaching the action shows the tooltip around it, and a click acts", async () => {
  const click = mock(() => undefined)
  const button = render(null, click)

  await act(async () => void button().parentElement!.dispatchEvent(new PointerEvent("pointerover", { pointerType: "mouse", bubbles: true })))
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
