import { expect, test } from "bun:test"

import { SUMMARY_CHARS } from "@/chat/budget"
import {
  brackets,
  displayPath,
  folds,
  formatted,
  isLarge,
  jsonPointer,
  keyLabel,
  LARGE_CHARS,
  LARGE_NODES,
  leafText,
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

test.each<[string, unknown, string]>([
  ["null", null, "null"],
  ["a string, quoted", "yes", '"yes"'],
  ["a number", 42, "42"],
  ["a long string, cut to a summary", "x".repeat(SUMMARY_CHARS + 1), '"' + "x".repeat(SUMMARY_CHARS)],
])("%s reads as JSON writes it", (_name, value, expected) => {
  expect(leafText(value).startsWith(expected)).toBe(true)
})

test("keys read as indices or quoted names", () => {
  expect([keyLabel(0), keyLabel("a b")]).toEqual(["[0]", '"a b"'])
})

test("a container reads open, closed with an ellipsis, or empty", () => {
  const [open, closed] = visibleRows({ a: [1] }, { fold: folds(1), pages: new Map(), pageSize: 10, budget: 10 }).rows
  expect([brackets(open!), brackets(closed!), brackets({ ...closed!, value: [], count: 0, open: undefined })]).toEqual(["{", "[…]", "[]"])
})

test("a value JSON cannot write formats to nothing rather than throwing", () => {
  const cyclic: Record<string, unknown> = {}
  cyclic.self = cyclic
  expect(formatted(cyclic)).toBeUndefined()
  expect(formatted({ a: 1 })).toBe('{\n  "a": 1\n}')
})
