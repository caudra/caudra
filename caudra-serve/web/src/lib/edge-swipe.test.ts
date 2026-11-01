import { expect, test } from "bun:test"

import { isEdgeSwipe, type Point } from "@/lib/edge-swipe"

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
