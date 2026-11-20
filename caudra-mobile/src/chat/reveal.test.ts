import { expect, test } from "bun:test"

import { REVEAL_PX, revealedAfter, revealOffset } from "./reveal"

test.each([
  ["a shut row moved left", -30, false, -30],
  ["a shut row moved right", 40, false, 0],
  ["a shut row moved far left", -500, false, -REVEAL_PX],
  ["an open row moved right", 30, true, 30 - REVEAL_PX],
  ["an open row moved left", -30, true, -REVEAL_PX],
])("%s stays between its place and its button", (_, dx, open, expected) => {
  expect(revealOffset(dx, open)).toBe(expected)
})

test.each([
  ["a short swipe left leaves a shut row shut", -REVEAL_PX / 2, false, false],
  ["a swipe left past half its button opens a shut row", -REVEAL_PX / 2 - 1, false, true],
  ["a short swipe right keeps an open row open", REVEAL_PX / 2 - 1, true, true],
  ["a swipe right past half its button shuts an open row", REVEAL_PX / 2, true, false],
])("%s", (_, dx, open, expected) => {
  expect(revealedAfter(dx, open)).toBe(expected)
})
