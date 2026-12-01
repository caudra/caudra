import { afterEach, expect, test } from "bun:test"
import { join } from "node:path"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BinarySource } from "#web/binary/source"
import { importCompiled } from "#web/test/compiled"
import { DIFF_MODE_LABELS, setDiffMode } from "./kind"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const TEXT = "the text diff"
const HEX = "the hex view"
const SOURCE: BinarySource = { path: "scene.excalidraw", side: () => null, url: async () => "" }
const { VisualDiff } = await importCompiled<typeof import("./visual-diff")>(join(import.meta.dir, "visual-diff.tsx"))
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test("a mode chosen in a diff the React Compiler built shows at once", async () => {
  setDiffMode("drawing", "source")
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<VisualDiff kind="drawing" source={SOURCE} text={TEXT} hex={() => HEX} />))
  expect(document.body.textContent).toContain(TEXT)

  const hex = [...document.querySelectorAll<HTMLElement>('[role="radio"]')].find(option => option.textContent === DIFF_MODE_LABELS.hex)!
  await act(async () => hex.click())

  expect(document.body.textContent).toContain(HEX)
})
