import { expect, test } from "bun:test"

import { EDIT, FOLDS, MOVES, REINDENT, type Fixture } from "./fixtures"
import { diffModel, emphasis, engineNote, fallbackStructure, fileLine, lineCount, splitAlignment, splitLayout, unifiedLayout, type DiffStructure, type Excerpt, type Mark, type MarkKind } from "./model"

const FOLD_KEY = "fold:2:3"
const NONE: ReadonlySet<string> = new Set()
const TWELVE = Array.from({ length: 12 }, (_, index) => `line ${index + 1}`)
const text = (lines: string[]) => `${lines.join("\n")}\n`

const model = ({ old, next, structure }: Fixture) => diffModel(structure, { old, new: next })
const sorted = <T,>(lines: ReadonlyMap<number, T>) => [...lines].sort(([a], [b]) => a - b)

test.each<[string, string, number]>([
  ["empty", "", 0],
  ["no final break", "a", 1],
  ["final break", "a\n", 1],
  ["two lines", "a\nb", 2],
  ["CRLF", "a\r\nb\r\n", 2],
  ["one blank line", "\n", 1],
])("lineCount: %s", (_, input, expected) => {
  expect(lineCount(input)).toBe(expected)
})

test.each<[string, string | null]>([
  ["syntax:rust", null],
  ["line:no_grammar", null],
  ["line:client", null],
  ["line:diff_deadline", "Compared line by line: the comparison took too long."],
  ["line:file_too_large", "Compared line by line: the file is too large."],
])("engineNote: %s", (engine, expected) => {
  expect(engineNote(engine)).toBe(expected)
})

test("a moved block marks both ends, links them, and pads the side without it", () => {
  const moves = model(MOVES)
  expect(sorted(moves.kinds.new)).toEqual([[1, "moved"], [2, "moved"], [3, "moved"], [4, "added"]])
  expect(sorted(moves.kinds.old)).toEqual([[6, "removed"], [7, "moved"], [8, "moved"], [9, "moved"]])
  expect(moves.marks.new).toEqual([{ line: 1, from: 0, to: 14, kind: "moved" }, { line: 3, from: 0, to: 12, kind: "moved" }])
  expect(moves.links).toEqual({
    old: [{ line: 7, label: "Moved to L1", target: { side: "new", line: 1 } }],
    new: [{ line: 1, label: "Moved from L7", target: { side: "old", line: 7 } }],
  })
  expect(moves.changes).toEqual([{ old: 1, new: 1 }, { old: 6, new: 10 }])
  expect(moves.hunks).toEqual([{ index: 0, kind: "Moved", scope: undefined, old: { start: 1, end: 10 }, new: { start: 1, end: 10 } }])
  const split = splitLayout(moves, NONE)
  expect(split.old.gaps).toEqual([{ before: 1, rows: 4, opening: true }])
  expect(split.new.gaps).toEqual([{ before: 10, rows: 4, opening: false }])
  expect(split.new.headers).toEqual([{ before: 1, hunk: 0 }])
  const unified = unifiedLayout(moves, NONE)
  expect(unified.deleted).toEqual([{ before: 10, old: { start: 6, end: 10 } }])
  expect(sorted(unified.oldLines)).toEqual([[5, 1], [6, 2], [7, 3], [8, 4], [9, 5]])
})

test("a new file's empty side opens its hunk with a gap below the header", () => {
  const added = text(TWELVE.slice(0, 2))
  const split = splitLayout(diffModel(fallbackStructure("", added), { old: "", new: added }), NONE)
  expect(split.old.headers).toEqual([{ before: 1, hunk: 0 }])
  expect(split.old.gaps).toEqual([{ before: 1, rows: 2, opening: true }])
})

test("a reindented line is one paired row with its margins painted", () => {
  const reindent = model(REINDENT)
  expect(sorted(reindent.kinds.old)).toEqual([[3, "reindented"]])
  expect(sorted(reindent.kinds.new)).toEqual([[3, "reindented"]])
  expect(reindent.marks).toEqual({ old: [{ line: 3, from: 0, to: 4, kind: "whitespace" }], new: [{ line: 3, from: 0, to: 8, kind: "whitespace" }] })
  expect(reindent.changes).toEqual([{ old: 3, new: 3 }])
  expect(splitLayout(reindent, NONE).old.gaps).toEqual([])
  expect(unifiedLayout(reindent, NONE).deleted).toEqual([])
  expect(unifiedLayout(reindent, NONE).oldLines.get(3)).toBe(3)
})

test.each<[string, ReadonlySet<string>, { start: number; end: number }[], [number, number][]]>([
  ["collapsed", NONE, [{ start: 3, end: 9 }], [[1, 1], [10, 8]]],
  ["expanded", new Set([FOLD_KEY]), [], [[1, 1], [3, 2], [4, 3], [5, 4], [6, 5], [7, 6], [8, 7], [10, 8]]],
])("a reformatted run folds into one row until expanded: %s", (_, expanded, folds, oldLines) => {
  const folded = model(FOLDS)
  expect(folded.changes).toEqual([{ old: 2, new: 2 }])
  const unified = unifiedLayout(folded, expanded)
  expect(unified.folds.map(({ start, end }) => ({ start, end }))).toEqual(folds)
  expect(sorted(unified.oldLines)).toEqual(oldLines)
  const split = splitLayout(folded, expanded)
  expect(split.old.gaps).toEqual([{ before: 2, rows: 1, opening: false }, { before: 8, rows: 1, opening: false }])
  expect(split.old.folds).toEqual(expanded.size ? [] : [{ key: FOLD_KEY, label: "6 lines reformatted", start: 2, end: 8 }])
})

test.each<[string, Fixture, ReadonlySet<string>, [number, number][]]>([
  ["a moved block", MOVES, NONE, [[1, 5], [2, 6], [3, 7], [4, 8], [5, 9]]],
  ["a collapsed fold", FOLDS, NONE, [[1, 1], [8, 10]]],
  ["an expanded fold", FOLDS, new Set([FOLD_KEY]), [[1, 1], [2, 3], [3, 4], [4, 5], [5, 6], [6, 7], [7, 8], [8, 10]]],
])("wrapped split sides line up at every kept pair and both ends: %s", (_, fixture, expanded, pairs) => {
  const alignment = splitAlignment(model(fixture), expanded)
  expect(alignment.anchors).toEqual([
    ...pairs.map(([old, next]) => ({ old, new: next })),
    { old: lineCount(fixture.old) + 1, new: lineCount(fixture.next) + 1 },
  ])
  expect(alignment.starts).toEqual({ old: new Set([model(fixture).hunks[0].old.start]), new: new Set([model(fixture).hunks[0].new.start]) })
})

test("unchanged runs outside the hunks fold when long enough", () => {
  const old = text(TWELVE)
  const next = text(TWELVE.map((line, index) => index === 7 ? "line eight" : line))
  const structure: DiffStructure = { ...EDIT.structure, hunks: [{
    before_start: 5, after_start: 5, kind: "Edited", folds: [],
    rows: [["=", 5, 5], ["=", 6, 6], ["=", 7, 7], ["-", 8, []], ["+", 8, []], ["=", 9, 9], ["=", 10, 10], ["=", 11, 11]],
  }] }
  const unchanged = diffModel(structure, { old, new: next })
  expect(unifiedLayout(unchanged, NONE).folds).toEqual([{ key: "same:1", label: "4 unchanged lines", start: 1, end: 5 }])
  expect(unifiedLayout(unchanged, new Set(["same:1"])).folds).toEqual([])
  expect(unchanged.entries.at(-1)).toEqual({ kind: "same", old: { start: 12, end: 13 }, new: { start: 12, end: 13 } })
  expect(unifiedLayout(unchanged, NONE).deleted).toEqual([{ before: 8, old: { start: 8, end: 9 } }])
})

test.each<[string, string, string, DiffStructure["hunks"][number]["rows"][]]>([
  ["one changed line", "a\nb\nc\n", "a\nB\nc\n", [[["=", 1, 1], ["-", 2, [[0, 1, "c"]]], ["+", 2, [[0, 1, "c"]]], ["=", 3, 3]]]],
  ["an appended line", "a\n", "a\nb\n", [[["=", 1, 1], ["+", 2, []]]]],
  ["identical", "a\nb\n", "a\nb\n", []],
  ["a new file", "", "x\ny\n", [[["+", 1, []], ["+", 2, []]]]],
  ["two distant changes", text(TWELVE.slice(0, 11)), text(TWELVE.slice(0, 11).map((line, index) => index === 0 || index === 10 ? line.toUpperCase() : line)), [
    [["-", 1, [[0, 4, "c"]]], ["+", 1, [[0, 4, "c"]]], ["=", 2, 2], ["=", 3, 3], ["=", 4, 4]],
    [["=", 8, 8], ["=", 9, 9], ["=", 10, 10], ["-", 11, [[0, 4, "c"]]], ["+", 11, [[0, 4, "c"]]]],
  ]],
])("fallbackStructure: %s", (_, old, next, rows) => {
  expect(fallbackStructure(old, next).hunks.map(hunk => hunk.rows)).toEqual(rows)
})

type Span = [number, number, MarkKind]
const marksOf = (spans: Span[]): Mark[] => spans.map(([from, to, kind]) => ({ line: 1, from, to, kind }))

test.each<[string, string, Span[], boolean, Span[]]>([
  ["one token", "  const scale = 1", [[16, 17, "changed"]], true, [[16, 17, "changed"]]],
  ["tokens apart by whitespace join", "  return start + 59 * 60", [[17, 19, "changed"], [20, 21, "changed"], [22, 24, "changed"]], true, [[17, 24, "changed"]]],
  ["tokens apart by a chained call join", "  name.trim().lower()", [[7, 11, "changed"], [14, 19, "changed"]], true, [[7, 19, "changed"]]],
  ["tokens apart by a word stay apart", "  { name: input.name, role: \"guest\" }", [[16, 20, "changed"], [29, 34, "changed"]], true, [[16, 20, "changed"], [29, 34, "changed"]]],
  ["tokens apart by a long run of punctuation stay apart", "f(a) => {b}", [[2, 3, "changed"], [9, 10, "changed"]], true, [[2, 3, "changed"], [9, 10, "changed"]]],
  ["every word changed", "  const a = load()", [[2, 16, "changed"]], true, []],
  ["only punctuation changed", "})", [[1, 2, "changed"]], true, [[1, 2, "changed"]]],
  ["a line without a counterpart", "  extra(1)", [[2, 7, "changed"]], false, []],
  ["kinds stay apart", "    value", [[0, 4, "whitespace"], [4, 9, "changed"]], false, [[0, 4, "whitespace"]]],
  ["moved spans join like changed ones", "a b", [[0, 1, "moved"], [2, 3, "moved"]], false, [[0, 3, "moved"]]],
])("emphasis: %s", (_, text, spans, paired, expected) => {
  expect(emphasis(text, marksOf(spans), paired)).toEqual(marksOf(expected))
})

test.each<[string, Fixture, Record<"old" | "new", Span[]>]>([
  ["a paired edit keeps its token", EDIT, { old: [[16, 17, "changed"]], new: [[16, 17, "changed"]] }],
  ["an inserted line drops its emphasis", FOLDS, { old: [[0, 4, "whitespace"]], new: [[0, 8, "whitespace"]] }],
])("model emphasis: %s", (_, fixture, expected) => {
  const { marks } = model(fixture)
  expect(marks.old.filter(mark => mark.line === marks.old[0].line).map(({ from, to, kind }) => [from, to, kind])).toEqual(expected.old)
  expect(marks.new.filter(mark => mark.line === marks.new[0].line).map(({ from, to, kind }) => [from, to, kind])).toEqual(expected.new)
})

const EXCERPT: Excerpt = { old: [[1, 40], [4, 88]], new: [[1, 40], [5, 89]] }

test.each<[string, Excerpt | undefined, "old" | "new", number, number]>([
  ["a whole text numbers itself", undefined, "new", 7, 7],
  ["the first run starts where its hunk does", EXCERPT, "old", 2, 41],
  ["a later run restarts at its own hunk", EXCERPT, "old", 4, 88],
  ["each side keeps its own runs", EXCERPT, "new", 6, 90],
])("%s", (_name, excerpt, side, line, expected) => {
  expect(fileLine(excerpt, side, line)).toBe(expected)
})
