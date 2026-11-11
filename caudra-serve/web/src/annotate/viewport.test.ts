import { expect, test } from "bun:test"

import {
  MAX_ZOOM,
  clampView,
  fitScale,
  fitView,
  maxZoom,
  panBy,
  viewOf,
  viewScale,
  zoomAt,
  zoomToScale,
  type View
} from "./viewport"

const STAGE = { width: 800, height: 600 }
/** Twice the stage's width, so the fitted image is half size and 200 px shorter than the stage. */
const IMAGE = { width: 1600, height: 800 }
const FITTED: View = { zoom: 1, x: 0, y: 100 }

test.each<[string, { width: number; height: number }, number]>([
  ["a large image shrinks to fit", IMAGE, 0.5],
  ["a small image keeps its own size", { width: 200, height: 100 }, 1]
])("%s", (_, image, scale) => {
  expect(fitScale(STAGE, image)).toBe(scale)
})

test("the fitted view centres the image on the axis with room to spare", () => {
  expect(fitView(STAGE, IMAGE)).toEqual(FITTED)
})

test("zooming keeps the image point under the anchor in place", () => {
  const anchor = { x: 200, y: 300 }
  const before = { x: (anchor.x - FITTED.x) / 0.5, y: (anchor.y - FITTED.y) / 0.5 }
  const zoomed = zoomAt(FITTED, 2, anchor, STAGE, IMAGE)
  const scale = viewScale(zoomed, STAGE, IMAGE)
  expect(zoomed.zoom).toBe(2)
  expect({ x: zoomed.x + before.x * scale, y: zoomed.y + before.y * scale }).toEqual(anchor)
})

test.each<[string, number, number]>([
  ["zooming out stops at the fitted size", 0.1, 1],
  ["zooming in stops at the most zoom", 100, MAX_ZOOM]
])("%s", (_, factor, zoom) => {
  expect(zoomAt(FITTED, factor, { x: 0, y: 0 }, STAGE, IMAGE).zoom).toBe(zoom)
})

test("a tiny fitted image may still zoom to its own size", () => {
  const huge = { width: 80_000, height: 60_000 }
  expect(maxZoom(STAGE, huge)).toBe(100)
  expect(viewScale(zoomToScale(fitView(STAGE, huge), 1, STAGE, huge), STAGE, huge)).toBeCloseTo(1)
})

test("a pan stops where the image edge meets the stage edge", () => {
  const zoomed = zoomAt(FITTED, 2, { x: 0, y: 0 }, STAGE, IMAGE)
  expect(panBy(zoomed, 500, 500, STAGE, IMAGE)).toEqual({ zoom: 2, x: 0, y: 0 })
  expect(panBy(zoomed, -5000, -5000, STAGE, IMAGE)).toEqual({ zoom: 2, x: -800, y: -200 })
})

test("an image narrower than the stage stays centred however it pans", () => {
  expect(clampView({ zoom: 1, x: 300, y: -40 }, STAGE, IMAGE)).toEqual(FITTED)
})

test("the view of a box centres it and leaves a margin round it", () => {
  const view = viewOf({ x: 400, y: 200, width: 200, height: 100 }, STAGE, IMAGE)
  const scale = viewScale(view, STAGE, IMAGE)
  expect(scale).toBe(3.2)
  expect({ x: view.x + 500 * scale, y: view.y + 250 * scale }).toEqual({ x: 400, y: 300 })
})
