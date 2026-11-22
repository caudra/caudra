import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { EditorHelp, HELP_TITLE } from "./help"
import * as keys from "./keys"

const NOTHING = () => undefined

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test("the closed help builds none of its key labels, and opening it shows them", async () => {
  const labels = spyOn(keys, "keyLabel")
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)

  await act(async () => root.render(<EditorHelp open={false} onOpenChange={NOTHING} />))
  expect(labels).not.toHaveBeenCalled()

  await act(async () => root.render(<EditorHelp open onOpenChange={NOTHING} />))
  expect(document.body.textContent).toContain(HELP_TITLE)
  expect(labels).toHaveBeenCalled()
})
