import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useClock } from "#web/hooks/use-now"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const MINUTE_MS = 60_000
const HOUR_MS = 60 * MINUTE_MS
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  jest.useRealTimers()
})

test("a minute passing draws only the callers whose view of the time it changes", () => {
  jest.useFakeTimers()
  jest.setSystemTime(0)
  const draws = { minutes: 0, hours: 0 }
  function Minutes() {
    const minutes = useClock((now) => Math.floor(now / MINUTE_MS))
    draws.minutes++
    return <span>{minutes}</span>
  }
  function Hours() {
    const hours = useClock((now) => Math.floor(now / HOUR_MS))
    draws.hours++
    return <span>{hours}</span>
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  act(() => root.render(<><Minutes /><Hours /></>))
  Object.assign(draws, { minutes: 0, hours: 0 })

  act(() => jest.advanceTimersByTime(MINUTE_MS))

  expect(draws).toEqual({ minutes: 1, hours: 0 })
})
