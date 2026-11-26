import { expect, test } from "bun:test"

import { DRAWING_LIMITS } from "./limits"
import { pictureScale } from "./work"

const VIEW = { pixels: DRAWING_LIMITS.pixels, side: DRAWING_LIMITS.pictureSide, enlarge: DRAWING_LIMITS.pictureScale }
const CARD = { ...VIEW, pixels: 500_000 }
const ATTACHED = { pixels: 1568 * 1568, side: 1568, enlarge: 1 }
/** How far below the scale that would fill a budget exactly the rounded picture may fall. */
const SLACK = 0.98
/** Scene areas from square to a single line, odd sizes included, so rounding pushes a side up. */
const AREAS = [
  [1000, 1000],
  [2000.4, 1999.6],
  [60_000, 10],
  [10, 200_020],
  [0, 500],
  [0, 0],
  [3, 2],
  ...Array.from({ length: 300 }, (_, index) => [((index * 7_919) % 200_000) + 0.37, ((index * 104_729) % 4_001) + 0.61])
]

test.each([
  ["a viewer", VIEW],
  ["a card", CARD],
  ["an attachment", ATTACHED]
])("a picture for %s stays within its pixels and its longest side once the export rounds each side", (_, { pixels, side, enlarge }) => {
  const sideAt = (length: number, scale: number) => Math.max(1, Math.round(length * scale))
  for (const [width, height] of AREAS) {
    const scale = pictureScale(width, height, pixels, side, enlarge)
    const fill = Math.min(enlarge, side / width, side / height, Math.sqrt(pixels / (width * height)))
    expect({ width, height, area: sideAt(width, scale) * sideAt(height, scale) <= pixels }).toEqual({ width, height, area: true })
    expect(Math.max(sideAt(width, scale), sideAt(height, scale))).toBeLessThanOrEqual(side)
    expect(scale).toBeLessThanOrEqual(enlarge)
    expect(scale).toBeGreaterThanOrEqual(fill * SLACK)
  }
})
