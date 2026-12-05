import { expect, test } from "bun:test"

import { fuzzyRank, fuzzyScore } from "./fuzzy"

const LABELS = ["1 Intro", "2 Goals", "3 Roadmap", "4 Go to market", "12 Questions"]

test.each([
  ["", [0, 1, 2, 3, 4]],
  ["2", [1, 4]],
  ["12", [4]],
  ["gtm", [3]],
  ["GOALS", [1]],
  ["go", [1, 3]],
  ["xyz", []],
])("%p ranks the slides %o", (query, ranked) => {
  expect(fuzzyRank(query, LABELS)).toEqual(ranked)
})

test("letters in a run score over the same letters apart", () => {
  expect(fuzzyScore("road", "3 Roadmap")!).toBeGreaterThan(fuzzyScore("road", "Rob's old ad")!)
})
