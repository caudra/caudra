import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { afterEach, expect, test } from "bun:test"
import { toast } from "sonner"

import { Toaster } from "#web/components/ui/sonner"
import { undoToast } from "#web/lib/toast"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const OPENER = "opener"
let root: Root

afterEach(() => {
  act(() => root.unmount())
  document.body.replaceChildren()
  toast.dismiss()
})

test("an undo starts with the focus where it was before the toast had it, so a dialog it opens can keep it", async () => {
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<><button id={OPENER} /><Toaster /></>))
  document.getElementById(OPENER)!.focus()
  let focused: string | undefined
  await act(async () => {
    undoToast("Moved", () => { focused = document.activeElement?.id })
    await new Promise((resolve) => setTimeout(resolve))
  })
  const undo = document.querySelector<HTMLElement>("[data-sonner-toast] [data-action]")!
  await act(async () => {
    undo.focus()
    undo.click()
  })
  expect(focused).toBe(OPENER)
})
