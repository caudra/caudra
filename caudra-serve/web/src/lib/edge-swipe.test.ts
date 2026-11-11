import { expect, test } from "bun:test"

import { horizontalSwipe, isEdgeSwipe, type Point, type SwipeDirection } from "@/lib/edge-swipe"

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

test.each<[string, Point, Point, SwipeDirection | null]>([
  ["a swipe left", { x: 300, y: 400 }, { x: 100, y: 420 }, "left"],
  ["a swipe right inside the screen", { x: 100, y: 400 }, { x: 300, y: 380 }, "right"],
  ["a swipe right from the edge goes back instead", { x: 4, y: 400 }, { x: 200, y: 400 }, null],
  ["a swipe left from the edge", { x: 200, y: 400 }, { x: 4, y: 400 }, "left"],
  ["a swipe too short", { x: 200, y: 400 }, { x: 137, y: 400 }, null],
  ["a mostly vertical drag", { x: 200, y: 400 }, { x: 100, y: 500 }, null],
  ["a tap", { x: 200, y: 400 }, { x: 200, y: 400 }, null]
])("horizontal: %s", (_, start, end, direction) => {
  expect(horizontalSwipe(start, end)).toBe(direction)
})
