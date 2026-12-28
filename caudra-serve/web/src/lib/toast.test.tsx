import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { afterEach, expect, jest, test } from "bun:test"
import { toast } from "sonner"

import { Toaster } from "#web/components/ui/sonner"
import { undoToast } from "#web/lib/toast"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const OPENER = "opener"
const FIRST = "Moved a.ts to lib"
const SECOND = "Moved b.ts to lib"
const SHOWN_MS = 1_000
/** Longer than a toast takes to leave, and shorter than one is shown. */
const LEAVE_MS = 500
let root: Root

afterEach(() => {
  jest.useRealTimers()
  act(() => root.unmount())
  document.body.replaceChildren()
  toast.dismiss()
})

const pass = (ms: number) => act(async () => jest.advanceTimersByTime(ms))
const nextFrame = () => act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))
const shown = () => [...document.querySelectorAll("[data-sonner-toast][data-removed=false] [data-title]")].map((title) => title.textContent)

async function showToaster() {
  jest.useFakeTimers()
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<Toaster duration={SHOWN_MS} />))
}

async function offer(message: string) {
  await act(async () => { undoToast(message, () => {}) })
  await pass(0)
}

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

test("an undo takes the place of the one offered before it", async () => {
  await showToaster()
  await offer(FIRST)
  await offer(SECOND)
  await nextFrame()
  await nextFrame()
  expect(shown()).toEqual([SECOND])
})

test("an undo offered while the one before it leaves gets a toast that stays", async () => {
  await showToaster()
  await offer(FIRST)
  await pass(SHOWN_MS)
  expect(document.querySelectorAll("[data-sonner-toast][data-removed=true]").length).toBe(1)
  await offer(SECOND)
  await pass(LEAVE_MS)
  expect(shown()).toEqual([SECOND])
})
