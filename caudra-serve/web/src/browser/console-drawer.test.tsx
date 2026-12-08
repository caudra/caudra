import { afterEach, expect, test } from "bun:test"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ConsoleSheet } from "#web/browser/console-drawer"
import type { ConsoleLine } from "#web/browser/console"
import { pageFeed } from "#web/browser/use-browser"
import { drag, settled, type At } from "#web/test/touch"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const HEIGHT = 500
const X = 200
const TAB = "t1"
const LINES: ConsoleLine[] = [{ id: 0, level: "error", text: "boom", url: null, ts: 0 }]
const FEED = pageFeed()
FEED.setState({ console: { next: LINES.length, tabs: { [TAB]: LINES } } })
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function Console() {
  const [open, setOpen] = useState(true)
  return <ConsoleSheet open={open} setOpen={setOpen} feed={FEED} tab={TAB} clear={() => {}} cite={() => {}} citeBlocked={null} citeTo={null} />
}

async function mountOpen() {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<Console />))
  Object.defineProperty(sheet()!, "clientHeight", { value: HEIGHT })
}

const sheet = () => document.querySelector<HTMLElement>('[data-slot="sheet-content"]')
const down = (ys: number[]): At[] => ys.map(y => [X, y])

test("dragging the console's header down past the threshold slides the sheet out and closes it", async () => {
  await mountOpen()
  await drag(down([100, 111, 200, 300, 320]), { target: document.querySelector('[data-testid="console-sheet-header"]')! })
  expect(sheet()!.style.transform).toBe(`translateY(${HEIGHT}px)`)

  await settled(sheet()!)
  expect(sheet()).toBeNull()
})

test("dragging down in the log leaves the sheet open", async () => {
  await mountOpen()
  await drag(down([100, 111, 200, 300, 320]), { target: document.querySelector('[aria-label="Console messages"] li')! })

  expect(sheet()).not.toBeNull()
  expect(sheet()!.style.transform).toBe("")
})
