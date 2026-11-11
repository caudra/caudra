import { expect, test } from "bun:test"

import { EDIT, FOLDS, MOVES, REINDENT, type Fixture } from "./fixtures"
import { hunkAt, hunkLines, keyText } from "./hunk"
import { diffModel, lineCount, type DiffStructure, type HunkRef, type Side } from "./model"

type Rows = DiffStructure["hunks"][number]["rows"]

const structureOf = (before_start: number, after_start: number, rows: Rows): DiffStructure => ({
  ...EDIT.structure, hunks: [{ before_start, after_start, kind: "Edited", folds: [], rows }],
})

test.each<[string, DiffStructure, [number, number], [number, number]]>([
  ["one changed line in context", EDIT.structure, [1, 3], [1, 3]],
  ["a moved block", MOVES.structure, [1, 9], [1, 9]],
  ["reindented lines count on both sides", FOLDS.structure, [1, 8], [1, 10]],
  ["a pure addition", structureOf(3, 4, [["=", 3, 4], ["+", 5, []], ["+", 6, []]]), [3, 1], [4, 3]],
  ["a pure deletion", structureOf(5, 5, [["=", 5, 5], ["-", 6, []], ["-", 7, []], ["=", 8, 6]]), [5, 4], [5, 2]],
  ["a new file", structureOf(0, 1, [["+", 1, []], ["+", 2, []]]), [0, 0], [1, 2]],
])("hunk lines: %s", (_name, structure, before, after) => {
  expect(hunkLines(structure, 0)).toEqual({ before, after })
})

test.each<[string, Fixture]>([["edit", EDIT], ["moves", MOVES], ["folds", FOLDS], ["reindent", REINDENT]])("hunk lines count what the model draws: %s", (_name, fixture) => {
  const model = diffModel(fixture.structure, { old: lineCount(fixture.old), new: lineCount(fixture.next) })
  for (const hunk of model.hunks) {
    const { before, after } = hunkLines(fixture.structure, hunk.index)
    expect([before[1], after[1]]).toEqual([hunk.old.end - hunk.old.start, hunk.new.end - hunk.new.start])
  }
})

const hunk = (index: number, old: [number, number], next: [number, number]): HunkRef => ({
  index, kind: "Edited", old: { start: old[0], end: old[1] }, new: { start: next[0], end: next[1] },
})
const HUNKS = [hunk(0, [1, 5], [1, 7]), hunk(1, [20, 20], [22, 24]), hunk(2, [30, 33], [34, 34])]

test.each<[string, Side, number, number | undefined]>([
  ["first line of a hunk", "new", 1, 0],
  ["last line of a hunk", "new", 6, 0],
  ["past a hunk's end", "new", 7, undefined],
  ["between hunks", "new", 15, undefined],
  ["old side of a hunk that adds only", "old", 20, 1],
  ["new side of a hunk that deletes only", "new", 34, 2],
  ["old side of a deletion", "old", 32, 2],
])("hunk at the cursor: %s", (_name, side, line, index) => {
  expect(hunkAt(HUNKS, side, line)?.index).toBe(index)
})

test.each([
  ["Mod-k Mod-Alt-s", "Mod+K Mod+Alt+S"],
  ["Mod-k Mod-r", "Mod+K Mod+R"],
])("key text: %s", (key, text) => {
  expect(keyText(key)).toBe(text)
})
