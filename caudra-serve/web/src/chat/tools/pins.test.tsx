import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { openRow, useEver, useOpen } from "@/chat/tools/pins"

const OPENED = "opened"
const SHUT = "shut"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  act(() => mounted.splice(0).forEach((root) => root.unmount()))
  document.body.replaceChildren()
})

function Row({ id, auto = false, folded = false, lasting }: { id: string; auto?: boolean; folded?: boolean; lasting?: boolean }) {
  const [open, setOpen] = useOpen(id, auto, folded, lasting)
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

function draw(row: ReactNode): () => string | null {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(row))
  return () => container.textContent
}

test("a row opened because it ran stays open once it settles, and when drawn again, until its work folds", () => {
  const text = draw(<Row id="pins:ran" auto />)
  expect(text()).toBe(OPENED)

  expect(draw(<Row id="pins:ran" />)()).toBe(OPENED)
  expect(draw(<Row id="pins:ran" folded />)()).toBe(SHUT)
})

test("a row opened only for now closes with what opened it, unless the reader opened it", () => {
  expect(draw(<Row id="pins:passing" auto lasting={false} />)()).toBe(OPENED)
  expect(draw(<Row id="pins:passing" />)()).toBe(SHUT)

  act(() => openRow("pins:passing"))
  expect(draw(<Row id="pins:passing" lasting={false} />)()).toBe(OPENED)
})

test("a row the reader opened stays open when its work folds", () => {
  shown("pins:chosen")
  act(() => document.querySelector<HTMLElement>('[data-row="pins:chosen"]')!.click())

  expect(draw(<Row id="pins:chosen" folded />)()).toBe(OPENED)
})

function Ever({ id, now }: { id: string; now: boolean }) {
  return useEver(id, now) ? OPENED : SHUT
}

test("a condition that held at a draw is remembered when the row is drawn again", () => {
  expect(draw(<Ever id="pins:never" now={false} />)()).toBe(SHUT)
  expect(draw(<Ever id="pins:ever" now />)()).toBe(OPENED)
  expect(draw(<Ever id="pins:ever" now={false} />)()).toBe(OPENED)
})
