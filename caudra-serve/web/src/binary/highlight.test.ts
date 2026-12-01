import { expect, test } from "bun:test"

import { alignedFrame, DILATION, highlight, MAX_HIGHLIGHT_PIXELS, MAX_REGIONS, type Pixels } from "./highlight"
import { highlightRefusal, pixelRefusal, tooManyPixels } from "./highlight-run"

type Color = readonly [number, number, number, number]

const WHITE: Color = [255, 255, 255, 255]
const NEAR_WHITE: Color = [250, 250, 250, 255]
const RED: Color = [220, 40, 40, 255]
const GREY: Color = [128, 128, 128, 255]
const BLACK: Color = [0, 0, 0, 255]
const CLEAR_BLACK: Color = [0, 0, 0, 0]
const CLEAR_WHITE: Color = [255, 255, 255, 0]
const SIZE = 40
const EDGE = 20
const SPOT = 10
const FAR = 30
/** Pixels between changed spots far enough apart to stay regions of their own. */
const GAP = 8

function image(paint: (x: number, y: number) => Color = () => WHITE, size = SIZE): Pixels {
  const data = new Uint8ClampedArray(size * size * 4)
  for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) data.set(paint(x, y), (y * size + x) * 4)
  return { width: size, height: size, data }
}

const spots = (places: [number, number][], color: Color, base = WHITE) => (x: number, y: number) => places.some(([px, py]) => px === x && py === y) ? color : base
const edge = (at: number, blend?: Color) => (x: number) => x < at ? BLACK : x === at && blend ? blend : WHITE

test("identical images have no regions", () => {
  expect(highlight(image(), image())).toEqual({ regions: [], count: 0, changed: 0, total: SIZE * SIZE })
})

test("a change within the tolerance is no change", () => {
  expect(highlight(image(), image(() => NEAR_WHITE)).changed).toBe(0)
})

test("a changed pixel is outlined, grown by the dilation", () => {
  const found = highlight(image(), image(spots([[SPOT, SPOT]], RED)))
  expect(found.changed).toBe(1)
  expect(found.regions).toEqual([{ x: SPOT - DILATION, y: SPOT - DILATION, width: 2 * DILATION + 1, height: 2 * DILATION + 1 }])
})

test("changes close together make one region, changes apart make two", () => {
  expect(highlight(image(), image(spots([[SPOT, SPOT], [SPOT + 2 * DILATION + 1, SPOT]], RED))).regions).toHaveLength(1)
  const apart = highlight(image(), image(spots([[SPOT, SPOT], [FAR, FAR]], RED)))
  expect(apart.regions).toHaveLength(2)
  expect(apart.changed).toBe(2)
})

test("past the outline budget, the largest regions are outlined in order and all are counted", () => {
  const across = Math.ceil(Math.sqrt(MAX_REGIONS + 1))
  const wide = { x: GAP / 2 + 1, y: GAP / 2 }
  const spot = (x: number, y: number) => (x % GAP === GAP / 2 && y % GAP === GAP / 2) || (x === wide.x && y === wide.y)

  const found = highlight(image(() => WHITE, across * GAP), image((x, y) => spot(x, y) ? RED : WHITE, across * GAP))

  expect([found.count, found.regions.length]).toEqual([across * across, MAX_REGIONS])
  expect(found.regions[0]).toEqual({ x: GAP / 2 - DILATION, y: GAP / 2 - DILATION, width: 2 * DILATION + 2, height: 2 * DILATION + 1 })
  expect(found.regions.every((region, index) => index === 0 || region.y >= found.regions[index - 1].y)).toBe(true)
})

test("a pixel that turns transparent changes, and one transparent in both does not", () => {
  expect(highlight(image(() => BLACK), image(spots([[SPOT, SPOT]], CLEAR_BLACK, BLACK))).changed).toBe(1)
  expect(highlight(image(() => CLEAR_BLACK), image(() => CLEAR_WHITE)).changed).toBe(0)
})

test("an edge anti-aliased again is no change, and an edge moved a pixel is", () => {
  expect(highlight(image(edge(EDGE)), image(edge(EDGE, GREY))).changed).toBe(0)
  expect(highlight(image(edge(EDGE)), image(edge(EDGE + 1))).changed).toBe(SIZE)
})

test("sides of one size share their frame", () => {
  const size = { width: 4, height: 3 }
  expect(alignedFrame(size, size, "scale")).toEqual({ ...size, old: { x: 0, y: 0, ...size }, new: { x: 0, y: 0, ...size } })
})

test("top left alignment frames both sides whole", () => {
  expect(alignedFrame({ width: 4, height: 8 }, { width: 6, height: 5 }, "top-left")).toEqual({
    width: 6, height: 8, old: { x: 0, y: 0, width: 4, height: 8 }, new: { x: 0, y: 0, width: 6, height: 5 },
  })
})

test("scaling fits the old side inside the new one, keeping its shape", () => {
  expect(alignedFrame({ width: 200, height: 100 }, { width: 100, height: 100 }, "scale")).toEqual({
    width: 100, height: 100, old: { x: 0, y: 0, width: 100, height: 50 }, new: { x: 0, y: 0, width: 100, height: 100 },
  })
})

test("images past the pixel cap as aligned are refused with their size", () => {
  const side = Math.sqrt(MAX_HIGHLIGHT_PIXELS)
  expect(highlightRefusal({ width: side + 1, height: 1 }, { width: 1, height: side }, "top-left")).toBe(tooManyPixels((side + 1) * side))
})

test("a side past the pixel cap is refused even where scaling fits it in a small frame", () => {
  const side = Math.sqrt(MAX_HIGHLIGHT_PIXELS)
  expect(pixelRefusal({ width: side + 1, height: side }, { width: 1, height: 1 }, "scale")).toBe(tooManyPixels((side + 1) * side))
})

/** A size behind getters, as an `ImageBitmap` keeps one. */
class Bitmap {
  get width() { return 4 }
  get height() { return 3 }
}

test.each(["top-left", "scale"] as const)("a frame aligned %s reads sizes kept behind getters", alignment => {
  const size = { width: 4, height: 3 }
  expect(alignedFrame(new Bitmap(), new Bitmap(), alignment)).toEqual({ ...size, old: { x: 0, y: 0, ...size }, new: { x: 0, y: 0, ...size } })
})
