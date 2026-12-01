import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { alignLines } from "./align"
import { COMPARE_MODES, compareBooks, compareSheets, insertedAndDeleted, MAX_ALIGNED_CELLS, narrowed, sheetName, type BookCell, type BookSheet, type CompareMode, type ValueType } from "./compare"

const BOLD = "bold"
const PLAIN = ""
const TEXT: ValueType = "text"
const NUMBER: ValueType = "number"
/** More lines than one call takes as arguments. */
const LONG_RUN = 1_000_000

type Typed = string | Partial<BookCell> & { input: string }

/** A sheet whose rows hold `rows` from A1 on, each cell showing and holding what was typed unless
 * it says. */
function sheet(name: string, rows: readonly (readonly (Typed | null)[])[]): BookSheet {
  return {
    name,
    rows: new Map(rows.flatMap((cells, row) => {
      const filled = cells.flatMap((cell, column) => cell === null ? [] : [[column + 1, typeof cell === "string" ? { input: cell, shown: cell, type: TEXT, value: cell, style: PLAIN } : { shown: cell.input, type: TEXT, value: cell.shown ?? cell.input, style: PLAIN, ...cell }] as const])
      return filled.length ? [[row + 1, new Map(filled)] as const] : []
    })),
  }
}

const changed = (old: BookSheet, next: BookSheet, mode: CompareMode = "both") => compareSheets(old, next, mode).cells.map(({ cell, kind, change }) => `${cell} ${kind} ${change}`)

const BEFORE = sheet("Q1", [["1", { input: "=A1*2", shown: "2" }, "label", "kept"]])
const AFTER = sheet("Q1", [["2", { input: "=A1*2", shown: "4" }, { input: "label", style: BOLD }, "kept"]])

test.each([
  ["both", ["A1 content changed", "B1 value changed"]],
  ["formulas", ["A1 content changed"]],
  ["values", ["A1 content changed", "B1 value changed"]],
] as const)("under %s, a cell counts when what it counts of it changed", (mode, cells) => {
  expect(changed(BEFORE, AFTER, mode)).toEqual([...cells])
})

test("a formula that computes another value shows the values beside it", () => {
  const formula = compareSheets(BEFORE, AFTER, "both").cells.find(cell => cell.cell === "B1")
  expect(formula?.values).toEqual({ before: "2", after: "4" })
})

test("a cell whose formatting alone changed is counted, not listed", () => {
  expect(compareSheets(BEFORE, AFTER, "both").formats).toEqual({ sheet: "Q1", count: 1, range: "C1" })
})

test("a cell retyped to show the same value is no change of values", () => {
  expect(changed(sheet("Q1", [[{ input: "=1+1", shown: "2" }]]), sheet("Q1", [[{ input: "=2", shown: "2" }]]), "values")).toEqual([])
})

test("a number shown in a new format is a formatting change, not a value change", () => {
  const old = sheet("Q1", [[{ input: "1.2", shown: "1.2", type: NUMBER, value: "1.2" }]])
  const next = sheet("Q1", [[{ input: "1.2", shown: "1.20", type: NUMBER, value: "1.2", style: BOLD }]])
  const diff = compareSheets(old, next, "both")
  expect([diff.cells, diff.formats]).toEqual([[], { sheet: "Q1", count: 1, range: "A1" }])
})

test("a result that moved past the digits shown is a value change, shown with its digits", () => {
  const old = sheet("Q1", [[{ input: "=A2/3", shown: "0.33", type: NUMBER, value: "0.331" }]])
  const next = sheet("Q1", [[{ input: "=A2/3", shown: "0.33", type: NUMBER, value: "0.332" }]])
  expect(compareSheets(old, next, "values").cells.map(({ kind, before, after }) => [kind, before.shown, after.value])).toEqual([["value", "0.331", "0.332"]])
})

test("numbers equal to 15 digits but not exactly are a value change, shown with every digit", () => {
  const old = sheet("Q1", [[{ input: "=A2+A3", shown: "0.3", type: NUMBER, value: "0.3" }]])
  const next = sheet("Q1", [[{ input: "=A2+A3", shown: "0.3", type: NUMBER, value: "0.30000000000000004" }]])
  expect(compareSheets(old, next, "values").cells.map(({ before, after }) => [before.shown, after.value])).toEqual([["0.3", "0.30000000000000004"]])
})

test("text that reads as the logical value it took the place of is a value change, shown with each type", () => {
  const old = sheet("Q1", [[{ input: "=B1", shown: "TRUE", type: "boolean", value: "TRUE" }]])
  const next = sheet("Q1", [[{ input: "=B1", shown: "TRUE", type: TEXT, value: "TRUE" }]])
  expect(compareSheets(old, next, "values").cells.map(({ before, after }) => [before.shown, after.value])).toEqual([["TRUE (boolean)", "TRUE (text)"]])
})

const ROWS = [["id", "name"], ["1", "ada"], ["2", "grace"], ["3", "alan"]]

test("an inserted row is one band of added cells, and the rows after it match", () => {
  const inserted = sheet("Q1", [ROWS[0], ROWS[1], ["9", "new"], ROWS[2], ROWS[3]])
  const diff = compareSheets(sheet("Q1", ROWS), inserted, "both")
  expect(diff.rows.filter(row => row.old === null)).toEqual([{ old: null, new: 3 }])
  expect(changed(sheet("Q1", ROWS), inserted)).toEqual(["A3 content added", "B3 content added"])
})

test("a deleted row is one band of removed cells, named where they were", () => {
  expect(changed(sheet("Q1", ROWS), sheet("Q1", [ROWS[0], ROWS[2], ROWS[3]]))).toEqual(["A2 content removed", "B2 content removed"])
})

test("an inserted column is one band of added cells, and the columns after it match", () => {
  const widened = sheet("Q1", ROWS.map(([id, name], row) => [id, `extra ${row}`, name]))
  const diff = compareSheets(sheet("Q1", ROWS), widened, "both")
  expect(diff.columns).toEqual([{ old: 1, new: 1 }, { old: null, new: 2 }, { old: 2, new: 3 }])
  expect(changed(sheet("Q1", ROWS), widened)).toEqual(["B1 content added", "B2 content added", "B3 content added", "B4 content added"])
})

test("a row inserted beside a column inserted still lines up both", () => {
  const both = sheet("Q1", [["id", "x", "name"], ["1", "x", "ada"], ["9", "x", "new"], ["2", "x", "grace"], ["3", "x", "alan"]])
  const diff = compareSheets(sheet("Q1", ROWS), both, "both")
  expect([diff.rows.filter(row => row.old === null), diff.columns.filter(column => column.old === null)]).toEqual([[{ old: null, new: 3 }], [{ old: null, new: 2 }]])
})

test("an edited cell in a row pairs the row with its old self", () => {
  expect(changed(sheet("Q1", ROWS), sheet("Q1", [ROWS[0], ROWS[1], ["2", "hopper"], ROWS[3]]))).toEqual(["B3 content changed"])
})

test("a row inserted beside an edited one leaves the edited one paired with its old self", () => {
  const old = sheet("Q1", [ROWS[0], ["1", "ada"], ["3", "alan"]])
  expect(changed(old, sheet("Q1", [ROWS[0], ["9", "new"], ["1", "ADA"], ["3", "alan"]]))).toEqual(["A2 content added", "B2 content added", "B3 content changed"])
})

/** `rows` from A1 on, then one cell in each of as many rows and columns past them as the aligned
 * limit allows, along a diagonal that stays put whatever `rows` holds. */
function past(rows: readonly (readonly string[])[]): BookSheet {
  const size = Math.sqrt(MAX_ALIGNED_CELLS) + 1
  const diagonal = Array.from({ length: size }, (_, index) => [size + index, new Map([[ROWS[0].length + index + 1, { input: "x", shown: "x", type: TEXT, value: "x", style: PLAIN }]])] as const)
  return { name: "Q1", rows: new Map([...sheet("Q1", rows).rows, ...diagonal]) }
}

test("a sheet past the aligned limit compares cells by address and says so", () => {
  const diff = compareSheets(past(ROWS), past([ROWS[0], ["9", "new"], ...ROWS.slice(1)]), "both")
  expect(diff.aligned).toBe(false)
  expect(diff.cells.length).toBe(8)
})

test("a sheet aligns by the rows and columns it fills, however far apart they are", () => {
  const far = (cells: readonly string[]) => ({ name: "Q1", rows: new Map(cells.map((input, index) => [(index + 1) * MAX_ALIGNED_CELLS, new Map([[1, { input, shown: input, type: TEXT, value: input, style: PLAIN }]])] as const)) })
  const diff = compareSheets(far(["a", "b", "c"]), far(["a", "x", "b", "c"]), "both")
  expect([diff.aligned, diff.rows.length, insertedAndDeleted(diff.rows), diff.cells.map(({ cell, change }) => `${cell} ${change}`)])
    .toEqual([true, 8, { inserted: MAX_ALIGNED_CELLS, deleted: 0 }, [`A${2 * MAX_ALIGNED_CELLS} added`]])
})

test("the only value moved down a row shows the empty row inserted above it and where it went", () => {
  const diff = compareSheets(sheet("Q1", [["v"]]), sheet("Q1", [[null], ["v"]]), "both")
  expect(diff.rows).toEqual([{ old: null, new: 1, count: 1 }, { old: 1, new: 2 }])
})

test("empty rows and columns inserted between filled ones show as inserted, as runs", () => {
  const diff = compareSheets(sheet("Q1", [["a", "b"], ["c", "d"]]), sheet("Q1", [["a", null, null, "b"], [null], [null], ["c", null, null, "d"]]), "both")
  expect([diff.rows, diff.columns, diff.cells]).toEqual([
    [{ old: 1, new: 1 }, { old: null, new: 2, count: 2 }, { old: 2, new: 4 }],
    [{ old: 1, new: 1 }, { old: null, new: 2, count: 2 }, { old: 2, new: 4 }],
    [],
  ])
})

test("a run of empty rows that grew keeps the rows both had and inserts the rest, past filled rows that changed", () => {
  const diff = compareSheets(sheet("Q1", [["a"], [null], ["p"], ["b"]]), sheet("Q1", [["a"], ["q"], [null], [null], [null], ["b"]]), "both")
  expect(diff.rows).toEqual([{ old: 1, new: 1 }, { old: null, new: 2 }, { old: 2, new: 3, count: 1 }, { old: null, new: 4, count: 2 }, { old: 3, new: null }, { old: 4, new: 6 }])
})

test("a long run of the same lines after a change aligns without spreading it into one call", () => {
  const same = Array.from({ length: LONG_RUN }, (_, index) => String(index))
  expect(alignLines(["x", ...same], ["y", ...same]).length).toBe(LONG_RUN + 1)
})

test("narrowing every change to a mode keeps what comparing under it keeps", () => {
  for (const mode of COMPARE_MODES) expect(narrowed([compareSheets(BEFORE, AFTER, "both")], mode)[0].cells).toEqual(compareSheets(BEFORE, AFTER, mode).cells)
})

test("sheets pair by name, a renamed one by its rows, and the rest stand added or removed", () => {
  const old = [sheet("Q1", ROWS), sheet("Draft", [["a"], ["b"]]), sheet("Gone", [["x"]])]
  const next = [sheet("Q1", ROWS), sheet("Fresh", [["new"]]), sheet("Final", [["a"], ["b"], ["c"]])]
  expect(compareBooks(old, next, "both").map(diff => [diff.old?.name ?? null, diff.new?.name ?? null, sheetName(diff), diff.cells.length])).toEqual([
    ["Q1", "Q1", "Q1", 0],
    [null, "Fresh", "Fresh", 1],
    ["Draft", "Final", "Final", 1],
    ["Gone", null, "Gone", 1],
  ])
})

test("lines unique on both sides anchor a moved block, and what lies between pairs in order", () => {
  expect(alignLines(["a", "b", "c", "d"], ["a", "c", "x", "d"])).toEqual([
    { old: 0, new: 0 },
    { old: 1, new: null },
    { old: 2, new: 1 },
    { old: null, new: 2 },
    { old: 3, new: 3 },
  ])
  expect(alignLines(["a", "b", "c"], ["a", "B", "c"])).toEqual([{ old: 0, new: 0 }, { old: 1, new: 1 }, { old: 2, new: 2 }])
})

type VectorCell = (Partial<BookCell> & { input: string }) | string | null
type VectorSheet = { name: string; rows: VectorCell[][] }
/** The cases the Rust summary reads too, so the two compares cannot drift. */
const SHARED = JSON.parse(readFileSync(new URL("../../../../../caudra-agent/src/media_diff/testdata/sheet-compare.json", import.meta.url), "utf8")) as { name: string; old: VectorSheet[] | null; new: VectorSheet[] | null; expected: unknown }[]
const vectorBook = (sheets: VectorSheet[] | null) => (sheets ?? []).map(({ name, rows }) => sheet(name, rows))

test.each(SHARED.map((vector) => [vector.name, vector] as const))("shared vector %s", (_, vector) => {
  const diffs = compareBooks(vectorBook(vector.old), vectorBook(vector.new), "both")
  expect(diffs.map((diff) => ({ old: diff.old?.name ?? null, new: diff.new?.name ?? null, aligned: diff.aligned, rows: diff.rows, columns: diff.columns, cells: diff.cells.map(({ sheet: _sheet, row: _row, column: _column, ...cell }) => cell), formats: diff.formats && { count: diff.formats.count, range: diff.formats.range } }))).toEqual(vector.expected as never)
})
