import { afterEach, expect, mock, test } from "bun:test"
import { act, useRef } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useClickOutside } from "#web/hooks/use-click-outside"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const INSIDE = "inside"
const OUTSIDE = "outside"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function Probe({ dismiss }: { dismiss: () => void }) {
  const panel = useRef<HTMLElement>(null)
  useClickOutside(panel, dismiss)
  return (
    <>
      <aside ref={panel}>
        <button id={INSIDE} />
      </aside>
      <button id={OUTSIDE} />
    </>
  )
}

type Step = ["pointerdown" | "pointercancel" | "click", typeof INSIDE | typeof OUTSIDE]

test.each<[string, Step[], boolean]>([
  ["a click outside", [["pointerdown", OUTSIDE], ["click", OUTSIDE]], true],
  ["a drag out of the panel", [["pointerdown", INSIDE], ["click", OUTSIDE]], false],
  ["a drag into the panel", [["pointerdown", OUTSIDE], ["click", INSIDE]], false],
  ["a keyboard click outside", [["click", OUTSIDE]], false],
  ["a touch that scrolled", [["pointerdown", OUTSIDE], ["pointercancel", OUTSIDE], ["click", OUTSIDE]], false],
])("%s dismisses: %p", (_name, steps, dismissed) => {
  const dismiss = mock(() => undefined)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<Probe dismiss={dismiss} />))

  for (const [type, target] of steps) {
    const event = type === "click" ? new MouseEvent(type, { bubbles: true }) : new PointerEvent(type, { bubbles: true })
    act(() => document.getElementById(target)!.dispatchEvent(event))
  }

  expect(dismiss).toHaveBeenCalledTimes(dismissed ? 1 : 0)
})
