import { expect, test } from "bun:test"

import {
  displayPath,
  folds,
  isLarge,
  jsonPointer,
  LARGE_CHARS,
  LARGE_NODES,
  ROW_BUDGET,
  search,
  SEARCH_NODES,
  visibleRows,
} from "@/chat/json-tree-rows"

test("paths keep punctuation, empty keys and array indices unambiguous", () => {
  const path = ["a", "~/", "", 0, "0", "b"]
  expect(jsonPointer(path)).toBe("/a/~0~1//0/0/b")
  expect(displayPath(path)).toBe('a["~/"][""][0]["0"].b')
})

test("wide, deep and long values start closed without traversing the whole value", () => {
  const wide = Array(LARGE_NODES + 1).fill(0)
  Object.defineProperty(wide, LARGE_NODES, {
    get() {
      throw Error("read past size limit")
    },
  })
  expect(isLarge(wide)).toBe(true)
  expect(isLarge({ s: "x".repeat(LARGE_CHARS) })).toBe(true)
  let deep: unknown = 1
  for (let level = 0; level < ROW_BUDGET * 10; level++) deep = [deep]
  const view = { fold: folds(Infinity), pages: new Map(), pageSize: Infinity, budget: ROW_BUDGET }
  expect(visibleRows(deep, view).rows.length).toBe(ROW_BUDGET)
})

test("search finds keys and scalars, stops on both match and traversal limits, and reports clipped strings", () => {
  expect(search({ needle: ["aNEEDLE", true], n: null }, "needle")).toEqual({
    paths: [["needle"], ["needle", 0]],
    partial: false,
  })
  expect(search([1, 1, 1], "1", 2)).toEqual({ paths: [[0], [1]], partial: true })
  expect(search(Array(SEARCH_NODES).fill(false), "missing")).toEqual({ paths: [], partial: true })
  expect(search("x".repeat(LARGE_CHARS), "missing").partial).toBe(true)
})
