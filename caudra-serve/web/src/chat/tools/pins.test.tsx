import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { openRow, useOpen } from "#web/chat/tools/pins"

const OPENED = "opened"
const SHUT = "shut"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  act(() => mounted.splice(0).forEach((root) => root.unmount()))
  document.body.replaceChildren()
})

function Row({ id }: { id: string }) {
  const [open, setOpen] = useOpen(id, false)
  return (
    <button type="button" data-row={id} onClick={() => setOpen(!open)}>
      {open ? OPENED : SHUT}
    </button>
  )
}

function shown(...ids: string[]): (id: string) => string | null {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(ids.map((id) => <Row key={id} id={id} />)))
  return (id) => container.querySelector(`[data-row="${id}"]`)?.textContent ?? null
}

test("a row opened from outside opens where it is drawn, and stays open when drawn again", () => {
  const text = shown("pins:drawn", "pins:other")

  act(() => openRow("pins:drawn"))
  openRow("pins:later")

  expect([text("pins:drawn"), text("pins:other")]).toEqual([OPENED, SHUT])
  expect(shown("pins:later")("pins:later")).toBe(OPENED)
})

test("a row the reader shuts after it was opened from outside stays shut", () => {
  const text = shown("pins:shut")
  act(() => openRow("pins:shut"))

  act(() => document.querySelector<HTMLElement>('[data-row="pins:shut"]')!.click())

  expect(text("pins:shut")).toBe(SHUT)
})
