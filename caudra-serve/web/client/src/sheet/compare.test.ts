import { expect, test } from "bun:test"

import { alignLines } from "./align"
import { compareBooks, compareSheets, MAX_ALIGNED_CELLS, sheetName, type BookCell, type BookSheet, type CompareMode } from "./compare"

const BOLD = "bold"
const PLAIN = ""

type Typed = string | Partial<BookCell> & { input: string }

/** A sheet whose rows hold `rows` from A1 on, each cell showing and holding what was typed unless
 * it says. */
function sheet(name: string, rows: readonly (readonly (Typed | null)[])[]): BookSheet {
  return {
    name,
    rows: new Map(rows.flatMap((cells, row) => {
      const filled = cells.flatMap((cell, column) => cell === null ? [] : [[column + 1, typeof cell === "string" ? { input: cell, shown: cell, value: cell, style: PLAIN } : { shown: cell.input, value: cell.shown ?? cell.input, style: PLAIN, ...cell }] as const])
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
  const old = sheet("Q1", [[{ input: "1.2", shown: "1.2", value: "1.2" }]])
  const next = sheet("Q1", [[{ input: "1.2", shown: "1.20", value: "1.2", style: BOLD }]])
  const diff = compareSheets(old, next, "both")
  expect([diff.cells, diff.formats]).toEqual([[], { sheet: "Q1", count: 1, range: "A1" }])
})

test("a result that moved past the digits shown is a value change, shown with its digits", () => {
  const old = sheet("Q1", [[{ input: "=A2/3", shown: "0.33", value: "3.31000000000000E-01" }]])
  const next = sheet("Q1", [[{ input: "=A2/3", shown: "0.33", value: "3.32000000000000E-01" }]])
  expect(compareSheets(old, next, "values").cells.map(({ kind, before, after }) => [kind, before.shown, after.value])).toEqual([["value", "0.331", "0.332"]])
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

test("a sheet past the aligned limit compares cells by address and says so", () => {
  const far = (rows: readonly (readonly string[])[]) => ({ name: "Q1", rows: new Map([...sheet("Q1", rows).rows, [MAX_ALIGNED_CELLS, new Map([[2, { input: "end", shown: "end", value: "end", style: PLAIN }]])]]) })
  const diff = compareSheets(far(ROWS), far([ROWS[0], ["9", "new"], ...ROWS.slice(1)]), "both")
  expect(diff.aligned).toBe(false)
  expect(diff.cells.length).toBe(8)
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
