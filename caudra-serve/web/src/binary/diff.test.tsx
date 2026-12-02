import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BinaryDiff, binaryModes, binaryPreviewKind, MODE_LABELS, type BinaryMode } from "./diff"
import { MAX_TEXT_BYTES } from "./encoding"
import type { BinarySideInfo, BinarySideName, BinarySource } from "./source"
import { MAX_TEXT_LINES, TOO_MANY_LINES } from "./text-diff"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PNG: BinarySideInfo = { size: 16, kind: "image/png", hash: "a".repeat(64) }
const BYTES: BinarySideInfo = { size: 8, kind: "application/octet-stream" }
const HTML: BinarySideInfo = { size: 8, kind: "text/html; charset=utf-8" }
const HEX = "hex view"
/** "café" then "naïve" on a line of their own, in Windows-1252: not UTF-8. */
const LATIN1_OLD = new Uint8Array([0x63, 0x61, 0x66, 0xe9, 0x0a])
const LATIN1_NEW = new Uint8Array([0x63, 0x61, 0x66, 0xe9, 0x0a, 0x6e, 0x61, 0xef, 0x76, 0x65, 0x0a])
const SETTLE_TIMEOUT_MS = 5000
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function source(path: string, old: BinarySideInfo | null, next: BinarySideInfo | null): BinarySource {
  const sides = { old, new: next }
  return { path, side: side => sides[side], url: async side => `https://example.test/${side}` }
}

/** A source whose sides read as `bytes`. */
function readable(path: string, bytes: Record<BinarySideName, Uint8Array>): BinarySource {
  const info = (side: BinarySideName): BinarySideInfo => ({ size: bytes[side].length, kind: BYTES.kind })
  return { ...source(path, info("old"), info("new")), read: async (side, offset, length) => bytes[side].slice(offset, offset + length) }
}

async function render(shown: BinarySource, hex?: () => string) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<BinaryDiff source={shown} hex={hex} />))
}

/** Lets reads answer and lazy modules load until `check` holds. */
async function settled(check: () => unknown) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => { await Bun.sleep(1) })
  }
}

const modes = () => [...document.querySelectorAll('[role="radio"]')].map(option => option.textContent)
const option = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="radio"]')].find(radio => radio.textContent === label)!
const labels = (shown: BinaryMode[]) => shown.map(mode => MODE_LABELS[mode])

test.each([
  ["image.png", PNG, PNG, null],
  ["blob", PNG, null, null],
  ["page", HTML, HTML, null],
  ["data.bin", BYTES, BYTES, null],
  ["paper.pdf", BYTES, null, null],
  ["clip.mp4", BYTES, null, "video"],
  ["budget.xlsx", BYTES, BYTES, null],
] as const)("%s previews as %p", (path, old, next, kind) => {
  expect(binaryPreviewKind(source(path, old, next))).toBe(kind)
})

const NO_BYTES = { hex: false, text: false }
const HEX_ONLY = { hex: true, text: false }
const BOTH_VIEWS = { hex: true, text: true }

test.each([
  ["pdf", NO_BYTES, ["preview"]],
  [null, NO_BYTES, []],
  [null, HEX_ONLY, ["hex"]],
  [null, BOTH_VIEWS, ["hex", "text"]],
  ["audio", HEX_ONLY, ["preview", "hex"]],
] as const)("a %p diff offers its modes", (kind, views, expected) => {
  expect(binaryModes(kind, views)).toEqual([...expected])
})

test("a file that does not preview shows its summary, and the hex view when given", async () => {
  await render(source("data.bin", BYTES, BYTES))
  expect(document.querySelector("figure")).toBeNull()
  expect(document.body.textContent).not.toContain(HEX)
  act(() => mounted.pop()!.unmount())

  await render(source("data.bin", BYTES, BYTES), () => HEX)

  expect(document.body.textContent).toContain(HEX)
})

test("text reads both sides in the encoding their bytes look like, and another when picked", async () => {
  await render(readable("latin.txt", { old: LATIN1_OLD, new: LATIN1_NEW }), () => HEX)
  expect(modes()).toEqual(labels(["hex", "text"]))

  await act(async () => option(MODE_LABELS.text).click())
  await settled(() => document.querySelector(`[aria-label="Diff for latin.txt"]`))

  const picker = document.querySelector<HTMLSelectElement>("select")!
  expect(picker.value).toBe("windows-1252")
  expect(document.body.textContent).toContain("café")
  expect(document.body.textContent).toContain("naïve")

  await act(async () => {
    picker.value = "utf-8"
    picker.dispatchEvent(new Event("change", { bubbles: true }))
  })
  await settled(() => document.body.textContent?.includes("caf\uFFFD"))
})

test("text past the line limit says so and leaves Hex", async () => {
  await render(readable("log.bin", { old: LATIN1_OLD, new: new TextEncoder().encode("\n".repeat(MAX_TEXT_LINES + 1)) }), () => HEX)
  await act(async () => option(MODE_LABELS.text).click())
  await settled(() => document.querySelector('[role="alert"]'))

  expect([document.querySelector('[role="alert"]')!.textContent, document.querySelector('[aria-label="Diff for log.bin"]'), modes()]).toEqual([TOO_MANY_LINES, null, labels(["hex", "text"])])
})

test.each([
  ["unknown", null],
  ["too large", MAX_TEXT_BYTES + 1],
])("a side of %s size offers no text", async (_, size) => {
  const shown = readable("data.bin", { old: LATIN1_OLD, new: LATIN1_NEW })
  await render({ ...shown, side: side => side === "old" ? { ...BYTES, size } : shown.side(side) }, () => HEX)
  expect(document.body.textContent).toContain(HEX)
  expect(modes()).toEqual([])
})
