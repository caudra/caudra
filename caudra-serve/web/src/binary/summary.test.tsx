import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { BinarySideInfo } from "./source"
import { BINARY_CHANGED, BinarySummary, binaryStatus, formatBytes, UNKNOWN_SIZE } from "./summary"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const OLD = { size: 16, kind: "image/png", hash: "a".repeat(64) }
const NEW = { size: 2048, kind: "image/png", hash: "b".repeat(64) }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render(old: BinarySideInfo | null, next: BinarySideInfo | null) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(<BinarySummary old={old} next={next} />))
  return document.querySelector<HTMLElement>('[role="group"]')!
}

test.each([
  [16, false, "16 bytes"],
  [1536, false, "1.5 kB"],
  [3 * 1024 * 1024, false, "3 MB"],
  [1024, true, "+1 kB"],
  [-16, true, "-16 bytes"],
  [0, true, "0 bytes"],
])("%p bytes read as the largest unit they fill", (bytes, signed, expected) => {
  expect(formatBytes(bytes, signed)).toBe(expected)
})

test.each([
  ["no old side", null, NEW, "Added"],
  ["no new side", OLD, null, "Deleted"],
  ["both sides", OLD, NEW, "Modified"],
] as const)("a change with %s is %s", (_, old, next, status) => {
  expect(binaryStatus(old, next)).toBe(status)
})

test("a modified file shows how its size moved and both short hashes", () => {
  const summary = render(OLD, NEW)

  expect(summary.textContent).toContain("Modified")
  expect(summary.textContent).toContain(`${formatBytes(OLD.size)} → ${formatBytes(NEW.size)}`)
  expect(summary.textContent).toContain(`(${formatBytes(NEW.size - OLD.size, true)})`)
  expect(summary.textContent).toContain("image/png")
  expect(summary.textContent).not.toContain("image/png →")
  expect(summary.textContent).toContain(`${"a".repeat(8)} → ${"b".repeat(8)}`)
})

test("an added file shows only its new side", () => {
  const summary = render(null, NEW)

  expect(summary.textContent).toContain("Added")
  expect(summary.textContent).not.toContain("→")
  expect(summary.textContent).toContain(formatBytes(NEW.size))
})

test("a side of unknown size says so and leaves out how the size moved", () => {
  const summary = render({ ...OLD, size: null }, NEW)

  expect(summary.textContent).toContain(`${UNKNOWN_SIZE} → ${formatBytes(NEW.size!)}`)
  expect(summary.textContent).not.toContain("(+")
})

test("the summary keeps the sentence for assistive technology", () => {
  const summary = render(OLD, NEW)
  const description = document.getElementById(summary.getAttribute("aria-describedby")!)

  expect(description?.textContent).toBe(BINARY_CHANGED)
})
