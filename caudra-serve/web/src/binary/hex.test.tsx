import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SIDE_LABELS } from "./diff"
import { BinaryHex, NO_BYTES } from "./hex"
import type { BinarySideInfo, BinarySideName, BinarySource } from "./source"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PATH = "data.bin"
const KIND = "application/octet-stream"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function source(sizes: Record<BinarySideName, number | null>): BinarySource {
  const info = (side: BinarySideName): BinarySideInfo => ({ size: sizes[side], kind: KIND })
  return { path: PATH, side: info, url: async () => "", read: async (_side, _offset, length) => new Uint8Array(length) }
}

async function render(shown: BinarySource) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<BinaryHex source={shown} />))
}

const grid = () => document.querySelector(`[role="grid"]`)
const option = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="radio"]')].find(radio => radio.textContent === label)!

test("a side of unknown size has no bytes to show, and the other side still does", async () => {
  await render(source({ old: null, new: 4 }))
  expect(grid()?.getAttribute("aria-label")).toBe(`${SIDE_LABELS.new}: ${PATH}`)

  await act(async () => option(SIDE_LABELS.old).click())

  expect(grid()).toBeNull()
  expect(document.body.textContent).toContain(NO_BYTES)
})

