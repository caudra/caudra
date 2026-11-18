import { expect, test } from "bun:test"

import { picked } from "#web/sessions/selection"

const ORDER = ["a", "b", "c", "d"]

test.each<[string[], string, string | null, string[]]>([
  [[], "b", null, ["b"]],
  [["b"], "b", null, []],
  [["b"], "d", null, ["b", "d"]],
  [["b"], "d", "b", ["b", "c", "d"]],
  [["c"], "a", "c", ["c", "a", "b"]],
  [["a"], "c", "gone", ["a", "c"]],
])("with %j picked, picking %s from %s leaves %j", (selected, id, anchor, expected) => {
  expect([...picked(new Set(selected), ORDER, id, anchor)]).toEqual(expected)
})
