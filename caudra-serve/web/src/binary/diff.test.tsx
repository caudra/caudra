import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ABSENT, BinaryDiff, binaryModes, binaryPreviewKind, MODE_LABELS, SIDE_LABELS, type BinaryMode } from "./diff"
import { MAX_TEXT_BYTES } from "./encoding"
import type { BinarySideInfo, BinarySideName, BinarySource } from "./source"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PNG: BinarySideInfo = { size: 16, kind: "image/png", hash: "a".repeat(64) }
const BYTES: BinarySideInfo = { size: 8, kind: "application/octet-stream" }
const HTML: BinarySideInfo = { size: 8, kind: "text/html; charset=utf-8" }
const SMALL = { width: 4, height: 4 }
const LARGE = { width: 8, height: 4 }
const HEX = "hex view"
const IMAGE_MODES: BinaryMode[] = ["2-up", "swipe", "onion", "difference"]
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
const figure = (side: BinarySideName) => document.querySelector(`figure[aria-label="${SIDE_LABELS[side]}"]`)!

/** Loads each side's image as the browser would, at `sizes`. */
function load(sizes: Record<BinarySideName, { width: number; height: number }>) {
  for (const side of ["old", "new"] as const) {
    const image = figure(side).querySelector("img")!
    Object.defineProperty(image, "naturalWidth", { value: sizes[side].width })
    Object.defineProperty(image, "naturalHeight", { value: sizes[side].height })
    act(() => image.dispatchEvent(new Event("load")))
  }
}

test.each([
  ["image.png", PNG, PNG, "image"],
  ["blob", PNG, null, "image"],
  ["page", HTML, HTML, null],
  ["data.bin", BYTES, BYTES, null],
  ["paper.pdf", BYTES, null, "pdf"],
  ["budget.xlsx", BYTES, BYTES, null],
] as const)("%s previews as %p", (path, old, next, kind) => {
  expect(binaryPreviewKind(source(path, old, next))).toBe(kind)
})

const NO_BYTES = { hex: false, text: false }
const HEX_ONLY = { hex: true, text: false }
const BOTH_VIEWS = { hex: true, text: true }

test.each([
  ["image", { old: SMALL, new: SMALL }, true, NO_BYTES, IMAGE_MODES],
  ["image", { old: SMALL, new: LARGE }, true, NO_BYTES, ["2-up", "swipe", "onion"]],
  ["image", { new: SMALL }, false, NO_BYTES, ["2-up"]],
  ["svg", {}, true, NO_BYTES, ["2-up", "swipe", "onion"]],
  ["pdf", {}, true, NO_BYTES, ["preview"]],
  [null, {}, true, NO_BYTES, []],
  [null, {}, true, HEX_ONLY, ["hex"]],
  [null, {}, true, BOTH_VIEWS, ["hex", "text"]],
  ["image", {}, false, HEX_ONLY, ["2-up", "hex"]],
] as const)("a %p diff with sizes %p offers its modes", (kind, sizes, both, views, expected) => {
  expect(binaryModes(kind, sizes, both, views)).toEqual([...expected])
})

test("an image offers the difference once both sides load at one size", async () => {
  await render(source("image.png", PNG, PNG))
  expect(modes()).toEqual(labels(["2-up", "swipe", "onion"]))

  load({ old: SMALL, new: SMALL })

  expect(modes()).toEqual(labels(IMAGE_MODES))
  expect(figure("old").textContent).toContain(`${SMALL.width} × ${SMALL.height}`)
})

test("images of different sizes are never differenced", async () => {
  await render(source("image.png", PNG, PNG))

  load({ old: SMALL, new: LARGE })

  expect(modes()).not.toContain(MODE_LABELS.difference)
})

test.each([
  ["old", null, PNG],
  ["new", PNG, null],
] as const)("an absent %s side says the file was added or deleted", async (side, old, next) => {
  await render(source("image.png", old, next))

  expect(figure(side).textContent).toContain(ABSENT[side])
  expect(figure(side).querySelector("img")).toBeNull()
  expect(modes()).toEqual([])
})

test("swipe lays the new side over the old", async () => {
  await render(source("image.png", PNG, PNG))

  await act(async () => option(MODE_LABELS.swipe).click())

  const [under, over] = [...document.querySelectorAll("img")]
  expect(under.src).toContain("old")
  expect(over.style.clipPath).toContain("inset")
  expect(document.querySelector('input[type="range"]')).not.toBeNull()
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
  expect(document.body.textContent).toContain("caf\uFFFD")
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
