import { expect, test } from "bun:test"

import { offsetAt, topFor, type SourceBlock } from "./markdown-sync"

/** A heading, a list holding two items, and a paragraph after a gap. */
const BLOCKS: SourceBlock[] = [
  { start: 0, top: 0, bottom: 40 },
  { start: 12, top: 50, bottom: 150 },
  { start: 12, top: 50, bottom: 100 },
  { start: 30, top: 100, bottom: 150 },
  { start: 60, top: 200, bottom: 260 },
]

test.each([
  [0, 0],
  [11, 0],
  [12, 50],
  [45, 100],
  [500, 200],
])("the source at offset %p shows at %p", (offset, top) => {
  expect(topFor(BLOCKS, offset)).toBe(top)
})

test("an offset before every element has no place", () => {
  expect(topFor([{ start: 5, top: 0, bottom: 10 }], 2)).toBeNull()
})

test.each([
  [0, 0],
  [60, 12],
  [120, 30],
  [170, 60],
  [300, null],
])("the top at %p shows the source at offset %p", (top, offset) => {
  expect(offsetAt(BLOCKS, top)).toBe(offset)
})
