import { expect, test } from "bun:test"

import { sampled } from "@/terminal/rtt"

const FIRST = 100
const LATER = 20

test("the first round trip sets the smoothed one, half of it the variation", () => {
  expect(sampled(null, FIRST)).toEqual({ srtt: FIRST, rttvar: FIRST / 2 })
})

test("a later round trip moves the smoothed one an eighth and the variation a quarter of the way", () => {
  const rtt = sampled(sampled(null, FIRST), LATER)

  expect(rtt.srtt).toBe(FIRST - (FIRST - LATER) / 8)
  expect(rtt.rttvar).toBe((FIRST / 2) * 0.75 + (FIRST - LATER) / 4)
})
