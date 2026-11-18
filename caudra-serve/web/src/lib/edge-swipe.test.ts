import { expect, test } from "bun:test"

import { finishes, isEdgeSwipe, rubberBand, settleSwipe, type Point, type Settle } from "#web/lib/edge-swipe"

const WIDTH = 400

test.each<[string, Point, Point, boolean]>([
  ["a swipe right from the edge", { x: 4, y: 400 }, { x: 200, y: 420 }, true],
  ["a swipe right from the edge's last pixel", { x: 24, y: 400 }, { x: 88, y: 400 }, true],
  ["a swipe that starts inside the screen", { x: 25, y: 400 }, { x: 200, y: 400 }, false],
  ["a swipe too short", { x: 4, y: 400 }, { x: 67, y: 400 }, false],
  ["a swipe left", { x: 20, y: 400 }, { x: 0, y: 400 }, false],
  ["a mostly vertical drag", { x: 4, y: 400 }, { x: 100, y: 500 }, false]
])("%s", (_, start, end, back) => {
  expect(isEdgeSwipe(start, end)).toBe(back)
})

test.each([[-300], [-40], [40], [300]])("a page with nothing beside it moves less than a finger dragged %p", offset => {
  const moved = rubberBand(offset, WIDTH)
  expect(Math.sign(moved)).toBe(Math.sign(offset))
  expect(Math.abs(moved)).toBeLessThan(Math.abs(offset))
})

test("a page with nothing beside it moves further the further the finger goes", () => {
  expect(rubberBand(200, WIDTH)).toBeGreaterThan(rubberBand(100, WIDTH))
  expect(rubberBand(-200, WIDTH)).toBeLessThan(rubberBand(-100, WIDTH))
})

test.each<[string, number, number, Settle]>([
  ["a page dragged left past the threshold turns to the next page", -160, 0, "next"],
  ["a page dragged right past the threshold turns to the previous page", 160, 0, "previous"],
  ["a short slow drag goes back", -60, -0.1, "back"],
  ["a short fast flick turns the page", -40, -0.8, "next"],
  ["a flick against the drag goes back", -200, 0.8, "back"],
  ["a page that never moved goes back", 0, 0, "back"],
])("%s", (_, offset, velocity, settle) => {
  expect(settleSwipe({ offset, velocity, width: WIDTH, previous: true, next: true })).toBe(settle)
})

test.each([
  ["previous", 300, 1],
  ["next", -300, -1],
])("with no %s page, a long fast drag toward it goes back", (side, offset, velocity) => {
  expect(settleSwipe({ offset, velocity, width: WIDTH, previous: side !== "previous", next: side !== "next" })).toBe("back")
})

test.each<[string, number, number, 1 | -1, boolean]>([
  ["a sheet dragged down past the threshold closes", 160, 0, 1, true],
  ["a sheet dragged left past the threshold closes", -160, 0, -1, true],
  ["a short slow drag stays", 60, 0.1, 1, false],
  ["a short flick closes", 40, 0.8, 1, true],
  ["a flick back the other way stays", 200, -0.8, 1, false],
  ["a drag the other way stays", -200, -0.8, 1, false],
])("%s", (_, offset, velocity, direction, closes) => {
  expect(finishes({ offset, velocity, size: WIDTH, direction })).toBe(closes)
})
