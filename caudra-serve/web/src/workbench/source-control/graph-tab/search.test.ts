import { expect, test } from "bun:test"

import type { GraphItem } from "../graph/use-graph"
import { highlight, matchPosition, searchMatches, stepMatch } from "./search"

const ROW = { id: null, kind: "node" as const, column: 0, color: "current" as const, input: [], output: [] }
const commit = (id: string, summary: string, author = "Ada"): GraphItem => ({
  row: { ...ROW, id },
  commit: { id, summary, body: null, author, email: `${author.toLowerCase()}@example.invalid`, committed: 0, parents: [], refs: [], boundary: false, remote_only: false },
})
const ITEMS: GraphItem[] = [
  { row: { ...ROW, kind: "outgoing" }, commit: null },
  commit("abcdef12", "Fix login"),
  commit("bcdef123", "Add logout", "Grace"),
  commit("cdef1234", "fix typo"),
]

test.each<[string, boolean, number[]]>([
  ["fix", false, [1, 3]],
  ["Fix", true, [1]],
  ["grace", false, [2]],
  ["abcd", false, [1]],
  ["cdef1", false, [3]],
  ["abc", false, []],
  ["", false, []],
])("%p (case-sensitive %p) matches %p", (query, caseSensitive, expected) => {
  expect(searchMatches(ITEMS, { query, caseSensitive })).toEqual(expected)
})

test("next and previous wrap around", () => {
  const matches = [1, 3, 7]
  expect(stepMatch(matches, null, 1)).toBe(1)
  expect(stepMatch(matches, null, -1)).toBe(7)
  expect(stepMatch(matches, 3, 1)).toBe(7)
  expect(stepMatch(matches, 7, 1)).toBe(1)
  expect(stepMatch(matches, 1, -1)).toBe(7)
  expect(stepMatch(matches, 4, -1)).toBe(3)
  expect(stepMatch([], 4, 1)).toBeNull()
})

test("the counter counts from one, and zero off the matches", () => {
  expect(matchPosition([1, 3, 7], 3)).toBe(2)
  expect(matchPosition([1, 3, 7], 4)).toBe(0)
  expect(matchPosition([1, 3, 7], null)).toBe(0)
})

test("highlighting cuts every occurrence out", () => {
  expect(highlight("Fix the fix", { query: "fix", caseSensitive: false })).toEqual([
    { text: "Fix", match: true }, { text: " the ", match: false }, { text: "fix", match: true },
  ])
  expect(highlight("Fix", { query: "", caseSensitive: false })).toEqual([{ text: "Fix", match: false }])
})
