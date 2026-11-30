import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { holdText } from "@/browser/hold"
import type { ClientMessage, TabHold } from "@/browser/schema"
import { HAND_BACK, HoldBar, NOTE, STOP_WAITING } from "#web/browser/hold"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const HELD: TabHold = { session: "ses_1", title: "Order the parts", reason: null, since: 0 }
const WROTE = "Logged in, the cart is ready"
const OFFLINE = "The browser is reconnecting."
const mounted: Root[] = []
const sent: ClientMessage[] = []
const send = (message: ClientMessage) => void sent.push(message)

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  sent.length = 0
})

async function render(unavailable: string | null) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<HoldBar hold={HELD} send={send} unavailable={unavailable} />))
}

const button = (label: string) =>
  [...document.querySelectorAll("button")].find((item) => item.textContent === label)!

async function handBackWith(text: string) {
  const field = document.querySelector<HTMLInputElement>(`[aria-label="${NOTE}"]`)!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => button(HAND_BACK).click())
}

test("a held tab says who waits for it and hands it back with the user's note", async () => {
  await render(null)

  await handBackWith(`  ${WROTE}  `)

  expect(document.querySelector('[role="status"]')!.textContent).toBe(holdText(HELD))
  expect(sent).toEqual([{ type: "handBack", note: WROTE }])
  expect(document.querySelector<HTMLInputElement>(`[aria-label="${NOTE}"]`)!.value).toBe("")
})

test("Stop the agent here keeps the tab and tells the waiting session to stop", async () => {
  await render(null)

  await act(async () => button(STOP_WAITING).click())

  expect(sent).toEqual([{ type: "stopWaiting" }])
})

test("an offline browser sends nothing from the hold controls", async () => {
  await render(OFFLINE)

  await handBackWith(WROTE)
  await act(async () => button(STOP_WAITING).click())

  expect(sent).toEqual([])
})
