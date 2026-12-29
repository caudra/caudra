import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"

import { Sticky } from "#web/components/surfaces/sticky"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const BrowserObserver = globalThis.IntersectionObserver
afterEach(() => {
  globalThis.IntersectionObserver = BrowserObserver
})

test("a header keeps scroll padding in the area it sticks in, also once a resized window scrolls another one", () => {
  const [page, dialog] = [document.createElement("div"), document.createElement("div")]
  page.append(dialog)
  document.body.append(page)
  const padding = () => [page, dialog].map((area) => area.style.scrollPaddingTop)
  const root = createRoot(dialog)

  dialog.style.overflowY = "auto"
  act(() => root.render(<Sticky style={{ position: "sticky" }}>Projects</Sticky>))
  expect(padding()).toEqual(["", "0px"])

  dialog.style.overflowY = "visible"
  page.style.overflowY = "auto"
  act(() => void dispatchEvent(new Event("resize")))
  expect(padding()).toEqual(["0px", ""])

  act(() => root.unmount())
  expect(padding()).toEqual(["", ""])
  page.remove()
})

test("a header that sticks elsewhere once the focus moved keeps scroll padding for its new place", () => {
  const area = document.body.appendChild(document.createElement("div"))
  area.style.overflowY = "auto"
  const root = createRoot(area)
  act(() => root.render(<Sticky style={{ position: "sticky", top: "82px" }}><input /></Sticky>))
  expect(area.style.scrollPaddingTop).toBe("82px")

  area.querySelector<HTMLElement>("[data-slot=sticky]")!.style.top = "38px"
  act(() => area.querySelector("input")!.focus())
  expect(area.style.scrollPaddingTop).toBe("38px")

  act(() => root.unmount())
  area.remove()
})

test("a header that comes loose is marked by the last report of its observer, and measured again", () => {
  let report!: (entries: unknown[]) => void
  globalThis.IntersectionObserver = class {
    constructor(callback: (entries: unknown[]) => void) {
      report = callback
    }
    observe() {}
    disconnect() {}
  } as unknown as typeof IntersectionObserver
  const area = document.body.appendChild(document.createElement("div"))
  area.style.overflowY = "auto"
  const root = createRoot(area)
  act(() => root.render(<Sticky style={{ position: "sticky", top: "82px" }}>Projects</Sticky>))
  const header = area.querySelector<HTMLElement>("[data-slot=sticky]")!
  const entry = (intersectionRatio: number, top: number) => ({ isIntersecting: intersectionRatio > 0, intersectionRatio, boundingClientRect: { top }, rootBounds: { top: 83 } })
  const [stuck, loose] = [entry(0.9, 82), entry(1, 120)]

  act(() => report([stuck]))
  expect(header.hasAttribute("data-stuck")).toBe(true)
  act(() => report([loose, stuck]))
  expect(header.hasAttribute("data-stuck")).toBe(true)
  act(() => report([stuck, loose]))
  expect(header.hasAttribute("data-stuck")).toBe(false)

  header.style.top = "38px"
  act(() => report([loose]))
  expect(area.style.scrollPaddingTop).toBe("38px")

  act(() => root.unmount())
  area.remove()
})
