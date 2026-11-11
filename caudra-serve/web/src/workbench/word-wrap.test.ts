import { expect, test } from "bun:test"

import { MAX_WRAP_INDENT, wrapIndent } from "./word-wrap"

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
