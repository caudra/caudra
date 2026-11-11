import { expect, test } from "bun:test"

import { isEdgeSwipe, rubberBand, settleSwipe, type Point, type Settle } from "@/lib/edge-swipe"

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
  ["a page dragged left past the threshold turns to the older commit", -160, 0, "older"],
  ["a page dragged right past the threshold turns to the newer commit", 160, 0, "newer"],
  ["a short slow drag goes back", -60, -0.1, "back"],
  ["a short fast flick turns the page", -40, -0.8, "older"],
  ["a flick against the drag goes back", -200, 0.8, "back"],
  ["a page that never moved goes back", 0, 0, "back"],
])("%s", (_, offset, velocity, settle) => {
  expect(settleSwipe({ offset, velocity, width: WIDTH, newer: true, older: true })).toBe(settle)
})

test.each([
  ["newer", 300, 1],
  ["older", -300, -1],
])("with no %s commit, a long fast drag toward it goes back", (side, offset, velocity) => {
  expect(settleSwipe({ offset, velocity, width: WIDTH, newer: side !== "newer", older: side !== "older" })).toBe("back")
})
