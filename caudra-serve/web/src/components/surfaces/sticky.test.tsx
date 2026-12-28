import { expect, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"

import { Sticky } from "#web/components/surfaces/sticky"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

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
