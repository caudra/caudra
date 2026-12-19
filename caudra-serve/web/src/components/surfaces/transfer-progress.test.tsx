import { afterEach, expect, test } from "bun:test"
import { act, type ReactElement } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TransferProgress, type TransferStep } from "#web/components/surfaces/transfer-progress"
import { formatBytes } from "#web/lib/bytes"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const TITLE = "Downloading Ubuntu desktop"
const TOTAL = 1_000_000
const STEPS: TransferStep[] = [
  { label: "Download", state: "current" },
  { label: "Unpack", state: "next" },
  { label: "Start", state: "next" },
]
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render(element: ReactElement) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(element))
  return document.querySelector<HTMLElement>('[role="progressbar"]')!
}

test("a transfer with a total shows a determinate bar whose value reads as its line", () => {
  const bar = render(<TransferProgress title={TITLE} transfer={{ key: "downloading", done: TOTAL / 2, total: TOTAL, bytesPerSecond: null, secondsLeft: null }} steps={STEPS} />)

  expect(bar.getAttribute("aria-valuenow")).toBe("50")
  expect(bar.getAttribute("aria-valuetext")).toBe(`${formatBytes(TOTAL / 2)} of ${formatBytes(TOTAL)}`)
  expect(document.querySelector('[aria-current="step"]')?.textContent).toBe("Download")
})

test("a phase without bytes shows an indeterminate bar named by its title", () => {
  const bar = render(<TransferProgress title="Starting the computer" transfer={null} />)

  expect(bar.dataset.state).toBe("indeterminate")
  expect(bar.hasAttribute("aria-valuenow")).toBe(false)
  expect(bar.getAttribute("aria-valuetext")).toBe("Starting the computer")
})
