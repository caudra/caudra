import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ConfirmAction } from "#web/components/surfaces/confirm-action"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const TITLE = "Revoke the token?"
const DETAIL = "Programs that use it stop reaching the hub."
const CONFIRM = "Revoke"
const ASK = "Revoke…"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render(onConfirm: () => void, destructive?: boolean) {
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(
    <ConfirmAction title={TITLE} detail={DETAIL} confirm={CONFIRM} onConfirm={onConfirm} destructive={destructive} testId="confirm">
      <button type="button">{ASK}</button>
    </ConfirmAction>
  ))
  act(() => [...container.querySelectorAll("button")].find((button) => button.textContent === ASK)!.click())
}

const dialog = () => document.querySelector('[role="alertdialog"]')
const confirm = () => document.querySelector<HTMLButtonElement>('[data-testid="confirm"]')!

test("the button asks first, with the title and what happens", () => {
  const onConfirm = mock(() => undefined)
  render(onConfirm)

  expect(dialog()?.textContent).toContain(TITLE)
  expect(dialog()?.textContent).toContain(DETAIL)
  expect(onConfirm).not.toHaveBeenCalled()
})

test.each([
  [undefined, "destructive"],
  [false, "default"],
])("destructive %p styles the confirm button %s", (destructive, variant) => {
  render(() => undefined, destructive)

  expect(confirm().dataset.variant).toBe(variant)
})

test("confirming acts once and closes", () => {
  const onConfirm = mock(() => undefined)
  render(onConfirm)

  act(() => confirm().click())

  expect(onConfirm).toHaveBeenCalledTimes(1)
  expect(dialog()).toBeNull()
})

test("cancelling closes without acting", () => {
  const onConfirm = mock(() => undefined)
  render(onConfirm)

  act(() => [...document.querySelectorAll("button")].find((button) => button.textContent === "Cancel")!.click())

  expect(onConfirm).not.toHaveBeenCalled()
  expect(dialog()).toBeNull()
})
