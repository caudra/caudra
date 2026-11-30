/** A pixel counts as changed once a channel moved more than this share of its range. */
export const COLOR_TOLERANCE = 0.1
/** How far a changed pixel reaches toward its neighbours before grouping, so specks of one change
 * make one region. */
export const DILATION = 2
/** The most pixels Highlight compares and Difference draws, in either side or the frame they share:
 * two RGBA frames of this many take 128 MiB. */
export const MAX_HIGHLIGHT_PIXELS = 4096 * 4096
/** The most regions Highlight outlines: the largest, when more changed. */
export const MAX_REGIONS = 500
/** A pixel with more identical neighbours than this sits in a flat area, never on an edge blend. */
const FLAT_NEIGHBOURS = 2
const CHANNELS = 4
const ALPHA = 3
const FULL = 255
const LUMA = [0.299, 0.587, 0.114] as const
const NEIGHBOURS = [[-1, -1], [0, -1], [1, -1], [-1, 0], [1, 0], [-1, 1], [0, 1], [1, 1]] as const

export type Size = { width: number; height: number }
export type Rect = { x: number; y: number; width: number; height: number }
export type Pixels = Size & { data: Uint8ClampedArray }
/** Where the sides of images of different sizes line up: their top left corners, or the old side
 * scaled to fit inside the new one. */
export type Alignment = "top-left" | "scale"
/** The frame both sides are drawn in, and where each lands in it. */
export type Frame = Size & { old: Rect; new: Rect }
/** The regions of changed pixels, at most `MAX_REGIONS` of the largest, top to bottom; how many
 * there are; and how many of the frame's pixels changed. */
export type Highlight = { regions: Rect[]; count: number; changed: number; total: number }

/** The frame two sides are compared in: the old size for equal sizes; else, aligned top left, one
 * that holds both, or the new side's, with the old scaled to fit inside it. */
export function alignedFrame(old: Size, next: Size, alignment: Alignment): Frame {
  const whole = ({ width, height }: Size): Rect => ({ x: 0, y: 0, width, height })
  if (alignment === "top-left" || (old.width === next.width && old.height === next.height))
    return { width: Math.max(old.width, next.width), height: Math.max(old.height, next.height), old: whole(old), new: whole(next) }
  const scale = Math.min(next.width / old.width, next.height / old.height)
  return { width: next.width, height: next.height, old: { x: 0, y: 0, width: Math.round(old.width * scale), height: Math.round(old.height * scale) }, new: whole(next) }
}

/** The changed pixels between two frames of one size, grouped into regions. A pixel changes when a
 * premultiplied channel moves past `COLOR_TOLERANCE`, unless it blends an edge between flat areas
 * in either frame, as anti-aliasing drawn again does. */
export function highlight(old: Pixels, next: Pixels): Highlight {
  const { width, height } = next
  const total = width * height
  const mask = new Uint8Array(total)
  let changed = 0
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      const at = y * width + x
      if (distance(old.data, at * CHANNELS, next.data, at * CHANNELS) <= COLOR_TOLERANCE) continue
      if (edgeBlend(old, next, x, y) || edgeBlend(next, old, x, y)) continue
      mask[at] = 1
      changed++
    }
  const found = changed ? regions(dilate(mask, width, height), width, height) : []
  return { regions: largest(found), count: found.length, changed, total }
}

/** The `MAX_REGIONS` largest of `found`, in the order found. */
function largest(found: Rect[]): Rect[] {
  if (found.length <= MAX_REGIONS) return found
  const kept = new Set([...found].sort((a, b) => b.width * b.height - a.width * a.height).slice(0, MAX_REGIONS))
  return found.filter(region => kept.has(region))
}

/** The largest change of a premultiplied channel or alpha between two pixels, as a share of its range. */
function distance(a: Uint8ClampedArray, i: number, b: Uint8ClampedArray, j: number): number {
  const alphaA = a[i + ALPHA] / FULL
  const alphaB = b[j + ALPHA] / FULL
  let most = Math.abs(alphaA - alphaB)
  for (let channel = 0; channel < ALPHA; channel++) most = Math.max(most, Math.abs(a[i + channel] * alphaA - b[j + channel] * alphaB) / FULL)
  return most
}

function luma(data: Uint8ClampedArray, i: number): number {
  const alpha = data[i + ALPHA] / FULL
  return LUMA.reduce((sum, weight, channel) => sum + weight * (data[i + channel] * alpha + FULL * (1 - alpha)), 0)
}

function same(data: Uint8ClampedArray, i: number, j: number): boolean {
  return data[i] === data[j] && data[i + 1] === data[j + 1] && data[i + 2] === data[j + 2] && data[i + ALPHA] === data[j + ALPHA]
}

/** The neighbours of (x, y) inside `size`, as pixel indexes. */
function* around({ width, height }: Size, x: number, y: number): Generator<number> {
  for (const [dx, dy] of NEIGHBOURS) {
    const nx = x + dx
    const ny = y + dy
    if (nx >= 0 && ny >= 0 && nx < width && ny < height) yield ny * width + nx
  }
}

/** Whether the pixel at `at` has more identical neighbours than an edge has. */
function flat(image: Pixels, at: number): boolean {
  const x = at % image.width
  const y = (at - x) / image.width
  let identical = 0
  for (const near of around(image, x, y)) if (same(image.data, at * CHANNELS, near * CHANNELS)) identical++
  return identical > FLAT_NEIGHBOURS
}

/** Whether (x, y) in `image` lies between a darker and a lighter neighbour, one of which sits in a
 * flat area of both frames: a blend along an edge, as anti-aliasing draws one. */
function edgeBlend(image: Pixels, other: Pixels, x: number, y: number): boolean {
  const at = y * image.width + x
  const own = luma(image.data, at * CHANNELS)
  let identical = 0
  let darkest = 0
  let lightest = 0
  let dark = -1
  let light = -1
  for (const near of around(image, x, y)) {
    if (same(image.data, at * CHANNELS, near * CHANNELS)) identical++
    const delta = luma(image.data, near * CHANNELS) - own
    if (delta < darkest) [darkest, dark] = [delta, near]
    if (delta > lightest) [lightest, light] = [delta, near]
  }
  if (identical > FLAT_NEIGHBOURS || dark < 0 || light < 0) return false
  return (flat(image, dark) && flat(other, dark)) || (flat(image, light) && flat(other, light))
}

/** `mask` grown by `DILATION` pixels in every direction. */
function dilate(mask: Uint8Array, width: number, height: number): Uint8Array {
  const across = new Uint8Array(mask.length)
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++)
      if (mask[y * width + x]) across.fill(1, y * width + Math.max(0, x - DILATION), y * width + Math.min(width, x + DILATION + 1))
  const grown = new Uint8Array(mask.length)
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++)
      if (across[y * width + x])
        for (let row = Math.max(0, y - DILATION); row <= Math.min(height - 1, y + DILATION); row++) grown[row * width + x] = 1
  return grown
}

/** The bounds of each 8-connected group of set pixels in `mask`, top to bottom. */
function regions(mask: Uint8Array, width: number, height: number): Rect[] {
  const found: Rect[] = []
  const stack = new Int32Array(mask.length)
  for (let start = 0; start < mask.length; start++) {
    if (!mask[start]) continue
    mask[start] = 0
    let size = 0
    stack[size++] = start
    let [left, top, right, bottom] = [width, height, 0, 0]
    while (size) {
      const at = stack[--size]
      const x = at % width
      const y = (at - x) / width
      left = Math.min(left, x)
      right = Math.max(right, x)
      top = Math.min(top, y)
      bottom = Math.max(bottom, y)
      for (const near of around({ width, height }, x, y))
        if (mask[near]) {
          mask[near] = 0
          stack[size++] = near
        }
    }
    found.push({ x: left, y: top, width: right - left + 1, height: bottom - top + 1 })
  }
  return found
}
