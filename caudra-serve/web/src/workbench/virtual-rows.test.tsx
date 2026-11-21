import { afterAll, afterEach, beforeAll, expect, test } from "bun:test"
import { act, useRef, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useVirtualRows } from "./virtual-rows"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

const ROW_PX = 20
const OVERSCAN = 2
const VIEWPORT_PX = 200
const KEYS = Array.from({ length: 50 }, (_, index) => `row-${index}`)
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!
const mounted: Root[] = []

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

test("a list drawn again with the same keys hands out the same rows in sight", async () => {
  const seen: unknown[] = []
  let redraw = () => {}
  function List() {
    const scroll = useRef<HTMLDivElement>(null)
    const [, setCount] = useState(0)
    redraw = () => setCount(count => count + 1)
    const { shown } = useVirtualRows(scroll, KEYS, ROW_PX, OVERSCAN)
    seen.push(shown)
    return <div ref={scroll}>{shown.length}</div>
  }
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<List />))
  const settled = seen.at(-1)

  await act(async () => redraw())

  expect(seen.at(-1)).toBe(settled)
})
