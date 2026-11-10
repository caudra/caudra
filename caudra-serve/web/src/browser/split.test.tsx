import { afterEach, expect, test } from "bun:test"
import { act, useEffect, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BrowserSplit } from "./split"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  localStorage.clear()
})

function Page({ mounts }: { mounts: string[] }) {
  useEffect(() => {
    mounts.push("page")
  }, [mounts])
  return <p>Page</p>
}

const handles = (container: HTMLElement) =>
  [...container.querySelectorAll('[role="separator"]')].map((handle) => handle.getAttribute("aria-label"))

test("each open pane gets its own handle below the page, which stays mounted as panes open and close", () => {
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  const mounts: string[] = []
  const show = (console: ReactNode, devtools: ReactNode) =>
    act(() => root.render(<BrowserSplit page={<Page mounts={mounts} />} console={console} devtools={devtools} />))

  show(null, null)
  expect(handles(container)).toEqual([])
  show(<p>Console</p>, null)
  expect(handles(container)).toEqual(["Resize console"])
  show(<p>Console</p>, <p>DevTools</p>)
  expect(handles(container)).toEqual(["Resize console", "Resize DevTools"])
  show(null, <p>DevTools</p>)
  expect(handles(container)).toEqual(["Resize DevTools"])
  expect(mounts).toEqual(["page"])
})
