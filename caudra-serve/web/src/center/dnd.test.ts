import { expect, test } from "bun:test"

import { dropZone, insertionIndex, type DropZone } from "#web/center/dnd"

const BOX = { left: 100, top: 50, width: 400, height: 200 }

test.each<[number, number, DropZone]>([
  [110, 150, "left"],
  [490, 150, "right"],
  [300, 55, "top"],
  [300, 245, "bottom"],
  [300, 150, "center"],
  [210, 150, "center"],
])("a drop at %d,%d lands on %s", (x, y, zone) => {
  expect(dropZone(BOX, x, y)).toBe(zone)
})

test.each([
  [0, 0],
  [149, 0],
  [151, 1],
  [260, 2],
  [999, 3],
])("a tab dropped at x=%d goes to index %d", (x, index) => {
  const tabs = [
    { left: 100, width: 100 },
    { left: 200, width: 50 },
    { left: 250, width: 80 },
  ]
  expect(insertionIndex(tabs, x)).toBe(index)
})
