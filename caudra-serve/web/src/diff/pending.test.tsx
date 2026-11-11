import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { COMPUTING, DiffPending, PENDING_DELAY } from "./pending"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test.each<[string, number, string]>([
  ["a quick diff shows nothing", PENDING_DELAY - 1, ""],
  ["a slow diff says it is computing", PENDING_DELAY, COMPUTING],
])("%s", async (_, elapsed, text) => {
  jest.useFakeTimers()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<DiffPending />))
  await act(async () => jest.advanceTimersByTime(elapsed))
  expect(container.querySelector('[role="status"]')?.textContent).toBe(text)
})
