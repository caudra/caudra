import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { approvalAsk, approvalOp } from "@/browser/approval"
import type { ClientMessage, TabApproval } from "@/browser/schema"
import { APPROVE, ApprovalBar, DO_IT_MYSELF, REJECT, REJECT_NOTE } from "#web/browser/approval"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const ASKED: TabApproval = {
  id: "apr_place-order-1",
  session: "ses_1",
  title: "Order the parts",
  reason: "places the order for 3 parts",
  op: "click",
  label: "Place order",
  role: "button",
  value: null,
  clipped: false,
  rect: null,
  since: 0,
}
const WHY = "Use the cheaper shipping"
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
  await act(async () => root.render(<ApprovalBar approval={ASKED} send={send} unavailable={unavailable} />))
}

const button = (label: string) =>
  [...document.querySelectorAll("button")].find((item) => item.textContent === label)!

async function rejectWith(text: string) {
  const field = document.querySelector<HTMLInputElement>(`[aria-label="${REJECT_NOTE}"]`)!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => button(REJECT).click())
}

test("an approval says who asks, why, and what runs once the user approves it", async () => {
  await render(null)

  await act(async () => button(APPROVE).click())

  expect(document.querySelector('[role="status"]')!.textContent).toBe(approvalAsk(ASKED) + approvalOp(ASKED))
  expect(sent).toEqual([{ type: "approve", approval: ASKED.id }])
})

test("a rejection carries the user's note, and taking over asks to do the op by hand", async () => {
  await render(null)

  await rejectWith(`  ${WHY}  `)
  await act(async () => button(DO_IT_MYSELF).click())

  expect(sent).toEqual([
    { type: "reject", approval: ASKED.id, note: WHY },
    { type: "takeOverApproval", approval: ASKED.id },
  ])
  expect(document.querySelector<HTMLInputElement>(`[aria-label="${REJECT_NOTE}"]`)!.value).toBe("")
})

test("an offline browser sends nothing from the approval controls", async () => {
  await render(OFFLINE)

  await act(async () => button(APPROVE).click())
  await rejectWith(WHY)
  await act(async () => button(DO_IT_MYSELF).click())

  expect(sent).toEqual([])
})
