import { expect, test } from "bun:test"

import { maxStickyRows, NOTHING_PINNED, revealOffset, stickyRows, treeSpans, type StickyPlacement } from "./sticky-rows"

const ROW = 10
const MAX = 7
/** a/ { b/ { c, d }, e }, f */
const TREE = [0, 1, 2, 2, 1, 0]
/** Changes: Staged Changes { src/ { one, two } }, Changes { three } */
const CHANGES = [0, 1, 2, 2, 0, 1]
const FLAT = [0, 0, 0]
const GEOMETRY = { rowHeight: ROW, margin: 0, inset: 0, max: MAX }

test("the subtrees of a tree's rows end where a row at their depth or above starts", () => {
  expect(treeSpans(TREE)).toEqual({ parent: Int32Array.from([-1, 0, 1, 1, 0, -1]), end: Int32Array.from([4, 3, 2, 3, 4, 5]) })
})

test.each<[string, readonly number[], number, number, StickyPlacement]>([
  ["nothing at the top of the list", TREE, 0, MAX, NOTHING_PINNED],
  ["nothing while content above the list is in sight", TREE, -5, MAX, NOTHING_PINNED],
  ["nothing while a folder sits within a pixel of its slot", TREE, 1, MAX, NOTHING_PINNED],
  ["a folder and its folder once its first child reaches the top", TREE, ROW, MAX, { indices: [0, 1], shift: 0 }],
  ["a folder whose last row reaches its slot sliding up", TREE, 25, MAX, { indices: [0, 1], shift: -5 }],
  ["only the outer folder once the inner one has scrolled past", TREE, 35, MAX, { indices: [0], shift: 0 }],
  ["the outer folder sliding up as its last row leaves", TREE, 42, MAX, { indices: [0], shift: -2 }],
  ["no more rows than the cap", TREE, 25, 1, { indices: [0], shift: 0 }],
  ["no row without rows under it", FLAT, 15, MAX, NOTHING_PINNED],
  ["a change group and its folder", CHANGES, 15, MAX, { indices: [0, 1], shift: 0 }],
  ["the next change group in place of the first", CHANGES, 45, MAX, { indices: [4], shift: 0 }],
])("pins %s", (_, depths, offset, max, expected) => {
  expect(stickyRows(treeSpans(depths), offset, ROW, max)).toEqual(expected)
})

test.each<[number, number]>([[100, 4], [1000, MAX], [20, 0]])("a list %ipx tall pins at most %i rows", (viewport, rows) => {
  expect(maxStickyRows(viewport, ROW)).toBe(rows)
})

test.each<[string, number, number, number, number | null]>([
  ["a row under its pinned folders scrolls below them", 3, 30, 50, 10],
  ["a row in sight stays put", 4, 30, 50, null],
  ["a row past the bottom scrolls up to it", 5, 0, 50, 10],
  ["a top-level row above the view scrolls to the top", 0, 30, 50, 0],
])("%s", (_, index, scrollTop, viewport, expected) => {
  expect(revealOffset(treeSpans(TREE), index, { ...GEOMETRY, scrollTop, viewport })).toBe(expected)
})
