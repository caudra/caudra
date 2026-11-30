import { afterEach, beforeEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { Highlight } from "#web/binary/highlight"
import type { BinarySideInfo, BinarySideName, BinarySource } from "#web/binary/source"
import { pixelRefusal, tooManyPixels } from "#web/binary/highlight-run"
import { ALIGNMENT_LABELS, highlightText, IMAGE_MODE_LABELS, imageKind, largestOutlined, NO_PIXELS_CHANGED, type ImageMode } from "./image"
import { DIFF_MODE_LABELS, setDiffMode, visualKindOf, type DiffMode } from "./kind"
import { TextVisualDiff, VisualDiff } from "./visual-diff"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PNG: BinarySideInfo = { size: 16, kind: "image/png" }
const SMALL = { width: 4, height: 4 }
const LARGE = { width: 8, height: 4 }
const TEXT = "the text diff"
const HEX = "the hex view"
const REFUSED = "This side is past what the viewer opens."
const FOUND: Highlight = { regions: [{ x: 1, y: 1, width: 2, height: 2 }, { x: 0, y: 3, width: 4, height: 1 }], count: 2, changed: 2, total: 16 }
const SVG_OLD = '<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4"/></svg>'
const SVG_NEW = '<svg xmlns="http://www.w3.org/2000/svg"><circle r="2"/></svg>'
/** Sides each under the pixel cap whose frame, lined up by their top left corners, is past it. */
const LONG = { width: 8192, height: 1 }
const TALL = { width: 1, height: 8192 }
const SIZED = /\/(\d+)x(\d+)$/
const SETTLE_TIMEOUT_MS = 5000
const mounted: Root[] = []
const realImage = globalThis.Image
const realBitmaps = { OffscreenCanvas: globalThis.OffscreenCanvas, createImageBitmap: globalThis.createImageBitmap }
const realCompare = imageKind.compare

/** An image that loads at the size its URL names. */
class SizedImage {
  onload: (() => void) | null = null
  onerror: (() => void) | null = null
  naturalWidth = 0
  naturalHeight = 0
  url = ""
  set src(url: string) {
    const [, width, height] = SIZED.exec(url) ?? [, SMALL.width, SMALL.height]
    Object.assign(this, { naturalWidth: Number(width), naturalHeight: Number(height) })
    this.url = url
    queueMicrotask(() => this.onload?.())
  }
}

beforeEach(() => {
  Object.assign(globalThis, { Image: SizedImage })
  localStorage.clear()
  for (const kind of ["image", "drawing"] as const) setDiffMode(kind, "visual")
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  Object.assign(globalThis, { Image: realImage, ...realBitmaps })
  imageKind.compare = realCompare
})

/** Images whose sides load at `sizes`, or fail with `failure`. */
function images(sizes: Partial<Record<BinarySideName, { width: number; height: number }>>, failure?: Error): BinarySource {
  return {
    path: "picture.png",
    side: side => sizes[side] ? PNG : null,
    url: async side => {
      if (failure) throw failure
      return `https://example.test/${side}/${sizes[side]!.width}x${sizes[side]!.height}`
    },
  }
}

async function render(node: React.ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(node))
}

async function settled(check: () => unknown) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => { await Bun.sleep(1) })
  }
}

const group = (name: string) => document.querySelector(`[role="radiogroup"][aria-label="${name}"]`)
const options = (name: string) => [...group(name)?.querySelectorAll('[role="radio"]') ?? []].map(option => option.textContent)
const checked = (name: string) => group(name)?.querySelector('[aria-checked="true"]')?.textContent
const choose = (name: string, label: string) => act(async () => [...group(name)!.querySelectorAll<HTMLElement>('[role="radio"]')].find(option => option.textContent === label)!.click())
const modeLabels = (modes: DiffMode[]) => modes.map(mode => DIFF_MODE_LABELS[mode])
const imageLabels = (modes: ImageMode[]) => modes.map(mode => IMAGE_MODE_LABELS[mode])

test.each([
  ["picture.png", [], "image"],
  ["logo.svg", [], "image"],
  ["blob", ["image/png"], "image"],
  ["notes.txt", [], null],
  ["budget.xlsx", [], "sheet"],
  ["scene.excalidraw", [], null],
] as const)("%s draws as %p", (path, types, kind) => {
  expect(visualKindOf(path, types)).toBe(kind)
})

test("an image diff opens Visual on Highlight when its sides match in size, and outlines each region", async () => {
  imageKind.compare = async (_sides, alignment) => ({ highlight: FOUND, alignment })
  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: SMALL })} hex={() => HEX} />)
  await settled(() => group("Image view"))

  expect(options("Diff view")).toEqual(modeLabels(["visual", "hex"]))
  expect(checked("Diff view")).toBe(DIFF_MODE_LABELS.visual)
  expect(options("Image view")).toEqual(imageLabels(["highlight", "2-up", "swipe", "onion", "difference"]))
  expect(checked("Image view")).toBe(IMAGE_MODE_LABELS.highlight)
  expect(document.querySelectorAll("[data-region]")).toHaveLength(FOUND.regions.length)
  expect(document.body.textContent).toContain(highlightText(FOUND))
  expect(group("Alignment")).toBeNull()
})

test("images of different sizes open side by side, and align for Highlight as chosen", async () => {
  const aligned: string[] = []
  imageKind.compare = async (_sides, alignment) => {
    aligned.push(alignment)
    return { highlight: FOUND, alignment }
  }
  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: LARGE })} />)
  await settled(() => group("Image view"))
  expect(checked("Image view")).toBe(IMAGE_MODE_LABELS["2-up"])
  expect(group("Alignment")).toBeNull()

  await choose("Image view", IMAGE_MODE_LABELS.highlight)
  expect(options("Alignment")).toEqual(Object.values(ALIGNMENT_LABELS))
  await choose("Alignment", ALIGNMENT_LABELS.scale)
  await settled(() => aligned.length === 2)

  expect(aligned).toEqual(["top-left", "scale"])
  expect(document.querySelectorAll("[data-region]")).toHaveLength(FOUND.regions.length)
})

test("Highlight refused says why and leaves the other image views", async () => {
  imageKind.compare = async () => ({ refused: REFUSED })
  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: SMALL })} />)
  await settled(() => group("Image view"))

  expect(options("Image view")).toEqual(imageLabels(["2-up", "swipe", "onion", "difference"]))
  expect(document.body.textContent).toContain(REFUSED)
})

test("Difference is offered only while it draws the sides as aligned within the pixel cap", async () => {
  imageKind.compare = async ({ old, new: next }, alignment) => ({ refused: pixelRefusal(old!, next!, alignment) ?? REFUSED })
  await render(<VisualDiff kind="image" source={images({ old: LONG, new: TALL })} />)
  await settled(() => group("Image view"))
  expect(options("Image view")).toEqual(imageLabels(["2-up", "swipe", "onion"]))
  expect(document.body.textContent).toContain(tooManyPixels(LONG.width * TALL.height))

  await choose("Alignment", ALIGNMENT_LABELS.scale)
  await settled(() => options("Image view").includes(IMAGE_MODE_LABELS.difference))
})

test("past the outline budget, Highlight says it outlines the largest regions", async () => {
  imageKind.compare = async (_sides, alignment) => ({ highlight: { ...FOUND, count: 600 }, alignment })
  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: SMALL })} />)
  await settled(() => document.querySelector("[data-region]"))
  expect(document.body.textContent).toContain(largestOutlined(FOUND.regions.length))
})

test("a Highlight that fails to run is refused with why, and leaves the other image views", async () => {
  Object.assign(globalThis, { OffscreenCanvas: class {}, createImageBitmap: async () => { throw new Error(REFUSED) } })
  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: SMALL })} />)
  await settled(() => group("Image view"))

  expect(options("Image view")).toEqual(imageLabels(["2-up", "swipe", "onion", "difference"]))
  expect(document.body.textContent).toContain(REFUSED)
})

test("Highlight keeps drawing what it found in its own alignment while the next one compares", async () => {
  imageKind.compare = (_sides, alignment) => alignment === "top-left" ? Promise.resolve({ highlight: FOUND, alignment }) : new Promise(() => {})
  await render(<VisualDiff kind="image" source={images({ old: LARGE, new: SMALL })} />)
  await settled(() => group("Image view"))
  await choose("Image view", IMAGE_MODE_LABELS.highlight)
  const shown = () => document.querySelector<HTMLImageElement>('[aria-label="Highlight"] img')?.style.width
  expect(shown()).toBe(`${(SMALL.width / LARGE.width) * 100}%`)

  await choose("Alignment", ALIGNMENT_LABELS.scale)
  expect(shown()).toBe(`${(SMALL.width / LARGE.width) * 100}%`)
})

test("an SVG's text diff draws its sides from their text, with the text diff as Source", async () => {
  imageKind.compare = async () => ({ refused: null })
  await render(<TextVisualDiff kind="image" path="logo.svg" old={SVG_OLD} next={SVG_NEW} text={TEXT} hex={() => HEX} />)
  await settled(() => document.querySelectorAll("img").length === 2)

  expect(options("Diff view")).toEqual(modeLabels(["visual", "source", "hex"]))
  expect([...document.querySelectorAll("img")].map(image => decodeURIComponent(image.src.slice(image.src.indexOf(",") + 1)))).toEqual([SVG_OLD, SVG_NEW])
  await choose("Diff view", DIFF_MODE_LABELS.source)
  expect(document.body.textContent).toContain(TEXT)
})

test("a binary file's diff whose sides read whole offers them decoded as Source", async () => {
  imageKind.compare = async () => ({ refused: null })
  const bytes = { old: new TextEncoder().encode(SVG_OLD), new: new TextEncoder().encode(SVG_NEW) }
  const source: BinarySource = {
    ...images({ old: SMALL, new: SMALL }),
    path: "logo.svg",
    side: side => ({ size: bytes[side].length, kind: "image/svg+xml" }),
    read: async (side, offset, length) => bytes[side].slice(offset, offset + length),
  }
  await render(<VisualDiff kind="image" source={source} hex={() => HEX} summary />)
  expect(options("Diff view")).toEqual(modeLabels(["visual", "source", "hex"]))

  await choose("Diff view", DIFF_MODE_LABELS.source)
  await settled(() => document.querySelector('[aria-label="Diff for logo.svg"]'))
  expect(document.body.textContent).toContain("circle")
})

test("an added image shows its one side", async () => {
  await render(<VisualDiff kind="image" source={images({ new: SMALL })} />)
  await settled(() => document.querySelector("img"))

  expect(group("Image view")).toBeNull()
  expect(document.querySelectorAll("img")).toHaveLength(1)
})

test("a side past the viewer's limits says why, and Source and Hex stay a click away", async () => {
  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: SMALL }, new Error(REFUSED))} text={TEXT} hex={() => HEX} />)
  await settled(() => document.querySelector('[role="alert"]'))

  expect(document.querySelector('[role="alert"]')!.textContent).toBe(REFUSED)
  await choose("Diff view", DIFF_MODE_LABELS.source)
  expect(document.body.textContent).toContain(TEXT)
})

test("the mode last chosen is remembered for its kind alone", async () => {
  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: SMALL })} text={TEXT} hex={() => HEX} />)
  await choose("Diff view", DIFF_MODE_LABELS.hex)
  act(() => mounted.pop()!.unmount())

  await render(<VisualDiff kind="image" source={images({ old: SMALL, new: SMALL })} text={TEXT} hex={() => HEX} />)
  expect(checked("Diff view")).toBe(DIFF_MODE_LABELS.hex)
  expect(document.body.textContent).toContain(HEX)
  act(() => mounted.pop()!.unmount())

  await render(<VisualDiff kind="drawing" source={images({ old: SMALL, new: SMALL })} text={TEXT} hex={() => HEX} />)
  expect(checked("Diff view")).toBe(DIFF_MODE_LABELS.source)
})

test.each<[string, Highlight, string]>([
  ["no change", { regions: [], count: 0, changed: 0, total: 16 }, NO_PIXELS_CHANGED],
  ["one region", { regions: [{ x: 0, y: 0, width: 1, height: 1 }], count: 1, changed: 1, total: 4 }, "1 region, 25% of pixels changed"],
  ["two regions", FOUND, "2 regions, 12.5% of pixels changed"],
  ["a speck", { regions: [{ x: 0, y: 0, width: 1, height: 1 }], count: 1, changed: 1, total: 10_000 }, "1 region, <0.1% of pixels changed"],
  ["more regions than it outlines", { ...FOUND, count: 1200 }, "1,200 regions, 12.5% of pixels changed"],
])("Highlight sums up %s", (_, found, text) => {
  expect(highlightText(found)).toBe(text)
})
