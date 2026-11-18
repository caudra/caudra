import { expect, test } from "bun:test"
import { SearchQuery } from "@codemirror/search"
import { EditorState, Text } from "@codemirror/state"

import { MAX_MATCHES } from "#web/workbench/occurrences"
import { findMatches, type DiffMode } from "./find"
import { deletedFindRows, findMarks, setFindMarks, FIND_CURRENT } from "./find-highlights"
import { FOLDS } from "./fixtures"
import { diffModel, fallbackStructure, type Excerpt } from "./model"

const OLD = "hit same\nhit old a\nhit old b\nhit end"
const NEXT = "hit same\nhit new\nhit end"
const QUERY = new SearchQuery({ search: "hit" })
const model = (old: string, next: string, excerpt?: Excerpt) => diffModel(fallbackStructure(old, next), { old, new: next }, excerpt)

test.each<[DiffMode, string[]]>([
  ["unified", ["new:1", "old:2", "old:3", "new:2", "new:3"]],
  ["split", ["new:1", "old:1", "new:2", "old:2", "old:3", "new:3", "old:4"]],
])("matches follow %s display order across unequal sides", (mode, expected) => {
  const result = findMatches(OLD, NEXT, model(OLD, NEXT), mode, QUERY)
  expect(result.matches.map(match => `${match.side}:${match.line}`)).toEqual(expected)
  for (const match of result.matches) expect((match.side === "old" ? OLD : NEXT).slice(match.from, match.to)).toBe(QUERY.search)
})

test.each<DiffMode>(["unified", "split"])("%s includes folded unchanged and reformatted runs", mode => {
  const text = Array.from({ length: 30 }, (_, index) => `line ${index}`).join("\n")
  const unchanged = model(text, text)
  const result = findMatches(text, text, unchanged, mode, new SearchQuery({ search: "line 15" }))
  expect(result.matches).toHaveLength(mode === "split" ? 2 : 1)
  expect(result.matches.every(match => match.fold === "same:1" && match.line === 16)).toBe(true)
  const reformatted = diffModel(FOLDS.structure, { old: FOLDS.old, new: FOLDS.next })
  const folded = findMatches(FOLDS.old, FOLDS.next, reformatted, mode, new SearchQuery({ search: "value_2" }))
  expect(folded.matches.map(match => [match.side, match.line, match.fold])).toEqual(mode === "split"
    ? [["new", 5, "fold:2:3"], ["old", 4, "fold:2:3"]]
    : [["new", 5, "fold:2:3"]])
})

test.each([
  [{ search: "hit" }, ["Hit", "hit", "hit"]],
  [{ search: "hit", caseSensitive: true }, ["hit", "hit"]],
  [{ search: "hit", wholeWord: true }, ["Hit", "hit"]],
  [{ search: "h.t", regexp: true }, ["Hit", "hit", "hit", "hat"]],
  [{ search: "[", regexp: true }, []],
  [{ search: "(?", regexp: true }, []],
  [{ search: "^", regexp: true }, []],
  [{ search: "" }, []],
] as const)("query options %j", (options, expected) => {
  const text = "Hit hits hit hat"
  const result = findMatches("", text, model("", text), "unified", new SearchQuery(options))
  expect(result.matches.map(match => text.slice(match.from, match.to))).toEqual([...expected])
  expect(result.invalid).toBe(options.search === "[" || options.search === "(?")
})

test.each<DiffMode>(["unified", "split"])("%s caps in display order, rather than search-side order", mode => {
  const old = Array.from({ length: MAX_MATCHES + 10 }, () => "hit old").join("\n")
  const next = "hit new"
  const result = findMatches(old, next, model(old, next), mode, QUERY)
  expect(result.capped).toBe(true)
  expect(result.matches).toHaveLength(MAX_MATCHES)
  expect(result.matches[0].side).toBe(mode === "split" ? "new" : "old")
  expect(result.matches.at(-1)?.line).toBe(mode === "split" ? MAX_MATCHES - 1 : MAX_MATCHES)
})

test("excerpt matches retain document offsets and deleted highlights use file lines", () => {
  const excerpt: Excerpt = { old: [[1, 40]], new: [[1, 70]] }
  const result = findMatches(OLD, NEXT, model(OLD, NEXT, excerpt), "unified", QUERY)
  const current = result.matches[1]
  expect(current).toMatchObject({ side: "old", line: 2, from: 9, to: 12 })
  expect([...deletedFindRows(Text.of(OLD.split("\n")), result.matches, current, excerpt)]).toEqual([
    [41, [{ from: 0, to: 3, current: true }]], [42, [{ from: 0, to: 3, current: false }]],
  ])
})

test("multiline and CRLF matches use CodeMirror positions and clip highlights to each deleted row", () => {
  const old = "hit\r\nold"
  const result = findMatches(old, "new", model(old, "new"), "unified", new SearchQuery({ search: "hit\\nold", regexp: true }))
  expect(result.matches[0]).toMatchObject({ side: "old", line: 1, from: 0, to: 7 })
  expect([...deletedFindRows(Text.of(["hit", "old"]), result.matches, result.matches[0])]).toEqual([
    [1, [{ from: 0, to: 3, current: true }]], [2, [{ from: 0, to: 3, current: true }]],
  ])
})

test("find marks map through edits and clear on close", () => {
  const { matches } = findMatches("", NEXT, model("", NEXT), "unified", QUERY)
  let state = EditorState.create({ doc: NEXT, extensions: findMarks })
  state = state.update({ effects: setFindMarks.of({ matches, current: matches[0], deleted: new Map() }) }).state
  expect(state.field(findMarks).decorations.size).toBe(matches.length)
  expect(state.field(findMarks).decorations.iter().value?.spec.class).toContain(FIND_CURRENT)
  state = state.update({ changes: { from: 0, insert: "prefix " } }).state
  expect(state.field(findMarks).decorations.iter().from).toBe("prefix ".length)
  state = state.update({ effects: setFindMarks.of({ matches: [], deleted: new Map() }) }).state
  expect(state.field(findMarks).decorations.size).toBe(0)
})
