import { expect, test } from "bun:test"

import { MAX_WRAP_INDENT, wrapIndent, wrappedRows } from "./word-wrap"

const TAB_SIZE = 4
const COLUMNS = 80

test.each([
  ["no indent", "let a = 1", 0],
  ["spaces", "    let a = 1", 4],
  ["a tab", "\tlet a = 1", TAB_SIZE],
  ["spaces then a tab", "  \tlet a = 1", TAB_SIZE],
  ["a blank line", "        ", 0],
  ["half the width", `${" ".repeat(COLUMNS / 2)}x`, 0],
  ["just under half the width", `${" ".repeat(COLUMNS / 2 - 1)}x`, COLUMNS / 2 - 1],
])("wrapped rows of a line with %s hang that deep", (_, text, columns) => {
  expect(wrapIndent(text, TAB_SIZE, COLUMNS)).toBe(columns)
})

test("a hanging indent stops at the deepest one drawn", () => {
  expect(wrapIndent(`${" ".repeat(MAX_WRAP_INDENT + 10)}x`, TAB_SIZE, 1000)).toBe(MAX_WRAP_INDENT)
})

const NARROW = 10

test.each([
  ["one that fits", "abcd efgh", 1],
  ["one exactly as wide", "abcde fghi", 1],
  ["words that wrap whole", "abcd efgh ijkl", 2],
  ["a word that fits only without its space", "abc defghi jklmnop", 3],
  ["a word wider than a row", "a".repeat(25), 3],
  ["a wide word after a short one", `ab ${"c".repeat(12)}`, 3],
  ["rows hanging under its indent", "    abcd efgh ijkl", 3],
  ["spaces that run past the edge", `abcdefghi${" ".repeat(3)}x`, 2],
])("a line of %s takes its rows", (_, text, rows) => {
  expect(wrappedRows(text, TAB_SIZE, NARROW)).toBe(rows)
})

test.each([
  ["fits after the text", "abcd", 6, 1],
  ["takes a row of its own", "abcd efgh", 2, 2],
  ["follows text that already wrapped", "abcd efgh ijkl", 5, 2],
])("a block after a line that %s", (_, text, trailing, rows) => {
  expect(wrappedRows(text, TAB_SIZE, NARROW, trailing)).toBe(rows)
})
