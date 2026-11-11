import { expect, test } from "bun:test"

import type { FileConflict, MergeRegion } from "@/workbench/schema"
import { both, classify, combination, inputs, mapLine, splitLines, starting, taken, toggle, unresolved, type Side, type Take } from "./model"

type Kind = MergeRegion["kind"]
type Ranges = [number, number]

function region(kind: Kind, base: Ranges, ours: Ranges, theirs: Ranges, result: Ranges): MergeRegion {
  return { kind, base, ours, theirs, result }
}

function conflict(base: string, current: string, incoming: string, regions: MergeRegion[], auto: string): FileConflict {
  return {
    kind: "text", labels: { current: "main", incoming: "topic", base: null }, base, current, incoming,
    result: null, result_hash: null, stage_ids: { base: "1", current: "2", incoming: "3" }, regions, auto_result: auto,
  }
}

/** One conflict on line 2, between an unchanged first and last line. */
const ONE = conflict("a\nb\nc\n", "a\nB\nc\n", "a\nX\nc\n", [
  region("unchanged", [0, 1], [0, 1], [0, 1], [0, 1]),
  region("conflict", [1, 2], [1, 2], [1, 2], [1, 2]),
  region("unchanged", [2, 3], [2, 3], [2, 3], [2, 3]),
], "a\nb\nc\n")
const ONE_REGION = ONE.regions[1]!

/** Current edits line 2 and incoming line 3: they touch, so they conflict, but they combine. */
const ADJACENT = conflict("a\nb\nc\nd\n", "a\nB\nc\nd\n", "a\nb\nC\nd\n", [
  region("unchanged", [0, 1], [0, 1], [0, 1], [0, 1]),
  region("conflict", [1, 3], [1, 3], [1, 3], [1, 3]),
  region("unchanged", [3, 4], [3, 4], [3, 4], [3, 4]),
], "a\nb\nc\nd\n")

/** A conflict, then an edit only incoming made, then another conflict. */
const TWO = conflict("a\nb\nc\nd\ne\n", "a\nB\nc\nd\nE\n", "a\nX\nc\nD\nY\n", [
  region("unchanged", [0, 1], [0, 1], [0, 1], [0, 1]),
  region("conflict", [1, 2], [1, 2], [1, 2], [1, 2]),
  region("unchanged", [2, 3], [2, 3], [2, 3], [2, 3]),
  region("theirs", [3, 4], [3, 4], [3, 4], [3, 4]),
  region("conflict", [4, 5], [4, 5], [4, 5], [4, 5]),
], "a\nb\nc\nD\ne\n")

test.each<[string, string[]]>([
  ["", []],
  ["a", ["a"]],
  ["a\n", ["a\n"]],
  ["a\nb", ["a\n", "b"]],
  ["a\r\nb\r\n", ["a\r\n", "b\r\n"]],
  ["\n\n", ["\n", "\n"]],
])("splitLines(%j)", (text, lines) => {
  expect(splitLines(text)).toEqual(lines)
})

test.each<[Take, Side, Take]>([
  ["base", "current", "current"],
  ["current", "incoming", "current+incoming"],
  ["incoming", "current", "incoming+current"],
  ["current", "current", "base"],
  ["current+incoming", "current", "incoming"],
  ["incoming+current", "current", "incoming"],
  ["edited", "incoming", "incoming"],
  ["combination", "current", "current"],
])("accepting from %s the %s side gives %s", (take, side, expected) => {
  expect(toggle(take, side)).toBe(expected)
})

test("accepting both puts the side clicked first", () => {
  expect([both("current"), both("incoming")]).toEqual(["current+incoming", "incoming+current"])
})

test.each<[Take, string | null]>([
  ["base", "b\n"],
  ["current", "B\n"],
  ["incoming", "X\n"],
  ["current+incoming", "B\nX\n"],
  ["incoming+current", "X\nB\n"],
  ["edited", null],
  ["combination", null],
])("taking %s of a conflict", (take, text) => {
  expect(taken(ONE_REGION, inputs(ONE), take)).toBe(text)
})

test.each<[string, string, string, string, string | null]>([
  ["edits on neighbouring lines", "a\nb\n", "A\nb\n", "a\nB\n", "A\nB\n"],
  ["edits on the same line", "a\nb\n", "A\nb\n", "Z\nb\n", null],
  ["an insertion where the other side edits", "a\nb\n", "x\na\nb\n", "A\nb\n", null],
  ["an insertion after the other side's edit", "a\nb\n", "A\nb\n", "a\nx\nb\n", "A\nx\nb\n"],
  ["a deletion beside an edit", "a\nb\nc\n", "b\nc\n", "a\nB\nc\n", "B\nc\n"],
])("combining %s", (_, base, current, incoming, expected) => {
  const lines = { base: splitLines(base), current: splitLines(current), incoming: splitLines(incoming) }
  const whole = region("conflict", [0, lines.base.length], [0, lines.current.length], [0, lines.incoming.length], [0, lines.base.length])
  expect(combination(whole, lines)).toBe(expected)
})

test.each<[string, Take]>([
  ["b\nc\n", "base"],
  ["B\nc\n", "current"],
  ["b\nC\n", "incoming"],
  ["B\nc\nb\nC\n", "current+incoming"],
  ["B\nC\n", "combination"],
  ["typed\n", "edited"],
  ["", "edited"],
])("a region holding %j is %s", (text, take) => {
  expect(classify(ADJACENT.regions[1]!, inputs(ADJACENT), text)).toBe(take)
})

test.each<[string, string | null, boolean, string, Take[]]>([
  ["no file on disk", null, true, ONE.auto_result!, ["base"]],
  ["markers still in the file", "a\n<<<<<<< HEAD\nB\n=======\nX\n>>>>>>> topic\nc\n", true, ONE.auto_result!, ["base"]],
  ["markers in an unsaved draft", "a\n<<<<<<< HEAD\nB\n=======\nX\n>>>>>>> topic\nc\n", false, ONE.auto_result!, ["base"]],
  ["the file on disk still the current side", ONE.current, true, ONE.auto_result!, ["base"]],
  ["a draft that accepted current", ONE.current, false, ONE.current!, ["current"]],
  ["incoming picked by hand", "a\nX\nc\n", true, "a\nX\nc\n", ["incoming"]],
  ["a hand edit", "a\nmine\nmore\nc\n", true, "a\nmine\nmore\nc\n", ["edited"]],
])("starting with %s", (_, draft, onDisk, text, takes) => {
  const start = starting(ONE, draft, onDisk)
  expect(start.text).toBe(text)
  expect(start.located).toBe(true)
  expect(start.tracked.map(tracked => tracked.take)).toEqual(takes)
})

test("a hand-resolved file finds each conflict between the text around it", () => {
  const start = starting(TWO, "a\nX\nmine\nc\nD\nE\n", true)
  expect(start.tracked).toEqual([{ index: 1, lines: [1, 3], take: "edited" }, { index: 4, lines: [5, 6], take: "current" }])
  expect(unresolved(start.tracked.map(tracked => tracked.take))).toBe(0)
})

test("a hand-resolved file that lost the text around its conflicts keeps its text and marks none", () => {
  expect(starting(TWO, "rewritten\n", true)).toEqual({ text: "rewritten\n", tracked: [], located: false })
})

test.each<[number, number]>([
  [0, 0],
  [5, 10],
  [7, 16],
  [10, 22],
  [12, 24],
  [30, 42],
  [35, 47],
])("line %d maps to %d", (line, expected) => {
  expect(mapLine([0, 5, 5, 10, 30], [0, 10, 12, 22, 42], line)).toBe(expected)
})
