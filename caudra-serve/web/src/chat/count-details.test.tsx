import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CountDetails } from "#web/chat/count-details"
import { HOVER_DELAY_MS } from "#web/hooks/use-hover"

const TITLE = "Exact counts"
const FACTS = [{ label: "Input", value: "1,200" }]
const COUNT = '[data-testid="count"]'

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** Lets Radix attach the listener that hears a press outside an open popover. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

function shown(): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <CountDetails title={TITLE} facts={FACTS} testId="count">
        1.2k
      </CountDetails>
    )
  )
  return container.querySelector<HTMLElement>(COUNT)!
}

async function press(count: HTMLElement, pointerType: string) {
  await act(async () => {
    count.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType }))
    count.click()
  })
  await settle()
}

const isOpen = (count: HTMLElement) => count.getAttribute("aria-expanded") === "true"

test.each(["mouse", "touch"])("a %s press opens a count, a press on the open count closes it, and the next opens it again", async (pointerType) => {
  const count = shown()
  const seen: boolean[] = []

  for (let presses = 0; presses < 3; presses++) {
    await press(count, pointerType)
    seen.push(isOpen(count))
  }

  expect(seen).toEqual([true, false, true])
})

test("a count a mouse rests on opens, a click keeps it open, and a second click closes it under the mouse", async () => {
  const count = shown()
  const seen: boolean[] = []
  jest.useFakeTimers()
  try {
    await act(async () => void count.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" })))
    expect(isOpen(count)).toBe(false)
    await act(async () => jest.advanceTimersByTime(HOVER_DELAY_MS))
  } finally {
    jest.useRealTimers()
  }
  await settle()
  seen.push(isOpen(count))

  for (let presses = 0; presses < 2; presses++) {
    await press(count, "mouse")
    seen.push(isOpen(count))
  }

  expect(seen).toEqual([true, true, false])
})

test("a press elsewhere closes an open count", async () => {
  const count = shown()
  await press(count, "mouse")

  await act(async () => {
    document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }))
    document.body.click()
  })

  expect(isOpen(count)).toBe(false)
})
