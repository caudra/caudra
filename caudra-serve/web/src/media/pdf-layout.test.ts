import { expect, test } from "bun:test"

import { AUTO_THUMBNAILS_HEIGHT, AUTO_THUMBNAILS_WIDTH, anchorAt, anchoredAt, mostShown, showsThumbnails, type Pages, type ThumbnailChoice } from "./pdf-layout"

const GAP = 16

/** Pages of `heights`, stacked from `GAP` down with `GAP` between them. */
function stacked(heights: number[]): Pages {
  const tops = heights.map((_, index) => GAP + heights.slice(0, index).reduce((sum, height) => sum + height + GAP, 0))
  return { count: heights.length, top: (index) => tops[index]!, bottom: (index) => tops[index]! + heights[index]! }
}

test.each([
  ["the first page at the top", 0, 600, 0],
  ["the page below once it fills more of the view", 400, 1000, 1],
  ["the page above while it fills more of the view", 200, 800, 0],
  ["the last page past the end", 1500, 2000, 2]
])("the page shown is %s", (_case, top, bottom, page) => {
  expect(mostShown(stacked([500, 500, 500]), top, bottom)).toBe(page)
})

test("the view keeps its place in a page that grows above it", () => {
  const before = stacked([500, 500, 500])
  const at = 800
  const anchor = anchorAt(before, at)
  expect(anchor.index).toBe(1)
  const after = stacked([900, 1000, 500])
  const restored = anchoredAt(after, anchor)
  expect((restored - after.top(1)) / (after.bottom(1) - after.top(1))).toBeCloseTo((at - before.top(1)) / 500)
})

const ROOM = { width: AUTO_THUMBNAILS_WIDTH, height: AUTO_THUMBNAILS_HEIGHT }

test.each<[string, ThumbnailChoice, number, { width: number; height: number }, boolean]>([
  ["opens on its own for pages in a large view", "auto", 2, ROOM, true],
  ["stays shut for a single page", "auto", 1, ROOM, false],
  ["stays shut in a short view", "auto", 2, { ...ROOM, height: AUTO_THUMBNAILS_HEIGHT - 1 }, false],
  ["stays shut in a narrow view", "auto", 2, { ...ROOM, width: AUTO_THUMBNAILS_WIDTH - 1 }, false],
  ["stays open once opened", "open", 1, { width: 0, height: 0 }, true],
  ["stays shut once closed", "closed", 2, ROOM, false]
])("the thumbnail strip %s", (_case, choice, pages, room, shown) => {
  expect(showsThumbnails(choice, pages, room)).toBe(shown)
})
