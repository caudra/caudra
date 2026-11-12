import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ABSENT, BinaryDiff, binaryModes, binaryPreviewKind, MODE_LABELS, SIDE_LABELS, type BinaryMode } from "./diff"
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
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function source(path: string, old: BinarySideInfo | null, next: BinarySideInfo | null): BinarySource {
  const sides = { old, new: next }
  return { path, side: side => sides[side], url: async side => `https://example.test/${side}` }
}

async function render(shown: BinarySource, hex?: () => string) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<BinaryDiff source={shown} hex={hex} />))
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
] as const)("%s previews as %p", (path, old, next, kind) => {
  expect(binaryPreviewKind(source(path, old, next))).toBe(kind)
})

test.each([
  ["image", { old: SMALL, new: SMALL }, true, false, IMAGE_MODES],
  ["image", { old: SMALL, new: LARGE }, true, false, ["2-up", "swipe", "onion"]],
  ["image", { new: SMALL }, false, false, ["2-up"]],
  ["svg", {}, true, false, ["2-up", "swipe", "onion"]],
  ["pdf", {}, true, false, ["preview"]],
  [null, {}, true, false, []],
  [null, {}, true, true, ["hex"]],
  ["image", {}, false, true, ["2-up", "hex"]],
] as const)("a %p diff with sizes %p offers its modes", (kind, sizes, both, hex, expected) => {
  expect(binaryModes(kind, sizes, both, hex)).toEqual([...expected])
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
