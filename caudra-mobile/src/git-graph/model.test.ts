import { expect, test } from "bun:test"

import type { FileDiff, GitGraph } from "@/workbench/schema"
import { diffLines, itemMatches, markerRange, matchBeyond, type GraphItem } from "./model"

const HASH = "0".repeat(64)
const ID = "abcdef1234567890"
const ITEM: GraphItem = {
  row: { id: ID, kind: "node", column: 0, color: "current", input: [], output: [] },
  commit: { id: ID, summary: "Fix lanes", body: "Long body", author: "Ada", email: "ada@example.invalid", committed: 0, parents: [], refs: [], boundary: false, remote_only: false },
}

function diff(rows: NonNullable<FileDiff["structure"]>["hunks"][number]["rows"], folds: [number, number][] = []): FileDiff {
  return {
    path: "a.ts", old: "one\r\ntwo\nthree\nfour\n", new: "one\ntwo\nthree\nFOUR\n", binary: false,
    structure: { version: 1, engine: "test", stat: { added: 1, removed: 1 }, old_hash: HASH, new_hash: HASH, moves: [], hunks: [{ before_start: 1, after_start: 1, kind: "Edited", scope: "fn main", folds, rows }] },
  }
}

test.each([
  ["fix", true],
  ["BODY", true],
  ["example.invalid", true],
  ["abcd", true],
  ["abc", false],
  ["bcdef", false],
  ["", false],
])("a search for %p matches: %p", (query, expected) => {
  expect(itemMatches(ITEM, query)).toBe(expected)
})

test("a match beyond the current one never wraps", () => {
  expect(matchBeyond([2, 5], 5, 1)).toBeNull()
  expect(matchBeyond([2, 5], 2, 1)).toBe(5)
  expect(matchBeyond([2, 5], 2, -1)).toBeNull()
  expect(matchBeyond([2, 5], null, -1)).toBe(5)
})

test("a diff reads each row's text from its side, folds unchanged runs, and opens a fold it is told to", () => {
  const rows: NonNullable<FileDiff["structure"]>["hunks"][number]["rows"] = [["=", 1, 1], ["=", 2, 2], ["=", 3, 3], ["~", 4, 4, [], []]]
  expect(diffLines(diff(rows, [[0, 3]]), new Set()).map(line => line.kind === "fold" ? `fold ${line.count}` : `${line.kind} ${line.text}`)).toEqual([
    "hunk @@ -1 +1 @@ fn main", "fold 3", "removed four", "added FOUR",
  ])
  expect(diffLines(diff(rows, [[0, 3]]), new Set(["0:0"])).slice(1, 4).map(line => "text" in line ? line.text : "")).toEqual(["one", "two", "three"])
})

test("the incoming and outgoing rows span from the merge base to the upstream's tip or HEAD", () => {
  const graph: Pick<GitGraph, "head" | "upstream"> = { head: "h", upstream: { name: "origin/main", tip: "t", ahead: 1, behind: 1, merge_base: "b" } }
  expect(markerRange("incoming", graph)).toEqual({ base: "b", revision: "t" })
  expect(markerRange("outgoing", graph)).toEqual({ base: "b", revision: "h" })
  expect(markerRange("outgoing", { ...graph, upstream: null })).toBeNull()
})
