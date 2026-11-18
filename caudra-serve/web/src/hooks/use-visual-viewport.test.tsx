import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useVisualViewport } from "#web/hooks/use-visual-viewport"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const LAYOUT_HEIGHT = 844
const KEYBOARD_INSET = "--keyboard-inset"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  Reflect.deleteProperty(window, "visualViewport")
  Reflect.deleteProperty(document.documentElement, "clientHeight")
  document.body.replaceChildren()
})

function Probe() {
  useVisualViewport()
  return null
}

test.each([
  ["ios_keyboard_over_the_layout_viewport", 500, 0, "344px"],
  ["ios_keyboard_with_the_viewport_scrolled", 500, 100, "244px"],
  ["android_resized_layout_viewport", LAYOUT_HEIGHT, 0, "0px"]
])("keyboard_inset_%s", (_name, height, offsetTop, inset) => {
  const viewport = Object.assign(new EventTarget(), { height, offsetTop, scale: 1 })
  Object.defineProperty(window, "visualViewport", { configurable: true, value: viewport })
  Object.defineProperty(document.documentElement, "clientHeight", { configurable: true, value: LAYOUT_HEIGHT })
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<Probe />))
  expect(document.documentElement.style.getPropertyValue(KEYBOARD_INSET)).toBe(inset)
  act(() => root.unmount())
  mounted.pop()
  expect(document.documentElement.style.getPropertyValue(KEYBOARD_INSET)).toBe("")
})
