import { beforeAll, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { initSync, Model } from "@ironcalc/wasm"

import { compareBooks } from "@/sheet/compare"
import { bookSheets, COMPARE_BUDGET, compareWorkbooks, tooManyCells, tooManyResults } from "./sheet-read"

const WASM = "@ironcalc/wasm/wasm_bg.wasm"
const BOOK = "Book"
const LOCALE = "en"
const LANGUAGE = "en"
const TIMEZONE = "UTC"
const SHEET = 0
const BOLD_PATH = "font.b"
const TRUE = "true"
const NUMBER_FORMAT = "num_fmt"
const TWO_DECIMALS = "0.00"
const QUOTED_SHEET = "Q1 'draft'"

beforeAll(() => {
  initSync({ module: readFileSync(require.resolve(WASM)) })
})

/** A workbook whose first sheet holds a price, a count, their product and a label. */
function budget(price: string): Model {
  const model = new Model(BOOK, LOCALE, TIMEZONE, LANGUAGE)
  model.setUserInput(SHEET, 1, 1, price)
  model.setUserInput(SHEET, 1, 2, "3")
  model.setUserInput(SHEET, 1, 3, "=A1*B1")
  model.setUserInput(SHEET, 1, 4, "label")
  return model
}

test("the engine's cells compare as typed, as computed, and as formatted alone", () => {
  const old = budget("10")
  const next = budget("20")
  next.updateRangeStyle({ sheet: SHEET, row: 1, column: 4, width: 1, height: 1 }, BOLD_PATH, TRUE)

  const [diff] = compareBooks(bookSheets(old), bookSheets(next), "both")

  expect(diff.cells.map(({ cell, kind, change, values }) => [cell, kind, change, values])).toEqual([
    ["A1", "content", "changed", null],
    ["C1", "value", "changed", { before: "30", after: "60" }],
  ])
  expect(diff.formats).toEqual({ sheet: "Sheet1", count: 1, range: "D1" })
  old.free()
  next.free()
})

/** A workbook whose A1 holds `input`, in the number format `format` unless null. */
function one(input: string, format: string | null): Model {
  const model = new Model(BOOK, LOCALE, TIMEZONE, LANGUAGE)
  model.setUserInput(SHEET, 1, 1, input)
  if (format) model.updateRangeStyle({ sheet: SHEET, row: 1, column: 1, width: 1, height: 1 }, NUMBER_FORMAT, format)
  return model
}

test("a number the engine shows in a new format changes no value", () => {
  const [old, next] = [one("1.2", null), one("1.2", TWO_DECIMALS)]
  const [diff] = compareBooks(bookSheets(old), bookSheets(next), "values")
  expect([diff.cells, diff.formats?.count]).toEqual([[], 1])
  old.free()
  next.free()
})

test("a result the engine moves past the digits shown changes its value", () => {
  const [old, next] = [one("=1/3", TWO_DECIMALS), one("=1.002/3", TWO_DECIMALS)]
  const [diff] = compareBooks(bookSheets(old), bookSheets(next), "values")
  expect(diff.cells.map(({ cell, before, after }) => [cell, before.shown, after.value])).toEqual([["A1", String(1 / 3), String(1.002 / 3)]])
  old.free()
  next.free()
})

/** A workbook whose first sheet holds `inputs` down column A, on a sheet named `name` if given. */
function column(inputs: readonly string[], name?: string): Model {
  const model = new Model(BOOK, LOCALE, TIMEZONE, LANGUAGE)
  if (name) model.renameSheet(SHEET, name)
  inputs.forEach((input, index) => model.setUserInput(SHEET, index + 1, 1, input))
  return model
}

test.each([
  ["equal to 15 digits but not exactly", "=0.1+0.2", "0.3", ["0.30000000000000004", "0.3"]],
  ["past the multiplier's range", "=1E+300", "=1E+300*(1+2^-52)", ["1e+300", String(1e300 * (1 + 2 ** -52))]],
  ["small", "=2^-1000*3", "=2^-1000*3*(1+2^-52)", [String(2 ** -1000 * 3), String(2 ** -1000 * 3 * (1 + 2 ** -52))]],
] as const)("numbers the engine computes %s compare by every bit", (_, before, after, values) => {
  const [old, next] = [column([before], QUOTED_SHEET), column([after], QUOTED_SHEET)]
  const [diff] = compareBooks(bookSheets(old), bookSheets(next), "values")
  expect(diff.cells.map(cell => [cell.before.shown, cell.after.value])).toEqual([[...values]])
  old.free()
  next.free()
})

test("a logical value and the text that reads as it compare as different values", () => {
  const [old, next] = [column(["=A2", "TRUE"]), column(["=A2", "'TRUE"])]
  const [diff] = compareBooks(bookSheets(old), bookSheets(next), "values")
  expect(diff.cells.map(({ cell, before, after }) => [cell, before.shown, after.value])).toEqual([["A1", "TRUE (boolean)", "TRUE (text)"], ["A2", "TRUE (boolean)", "TRUE (text)"]])
  old.free()
  next.free()
})

test("a workbook only one side holds compares as added, and every workbook opened is freed", () => {
  const model = budget("10")
  const bytes = model.toBytes()
  model.free()
  const opened: Model[] = []
  const open = (encoded: Uint8Array) => {
    const read = Model.fromBytes(encoded, LANGUAGE)
    opened.push(read)
    return read
  }

  const [diff] = compareWorkbooks(open, null, bytes)

  expect([diff.old, diff.cells.map(({ cell, change }) => `${cell} ${change}`)]).toEqual([null, ["A1 added", "B1 added", "C1 added", "D1 added"]])
  expect(opened).toHaveLength(1)
  for (const read of opened) expect(() => read.toBytes()).toThrow()
})

/** `inputs` down column A, in the engine's encoding. */
function encoded(inputs: readonly string[]): Uint8Array {
  const model = column(inputs)
  const bytes = model.toBytes()
  model.free()
  return bytes
}

const opened = (bytes: Uint8Array) => Model.fromBytes(bytes, LANGUAGE)

test.each([
  ["filled cells in a workbook", { ...COMPARE_BUDGET, cells: 2 }, tooManyCells(2)],
  ["cells, rows and columns in the result", { ...COMPARE_BUDGET, results: 2 }, tooManyResults(2)],
] as const)("a comparison past its budget of %s is refused with why", (_, budget, refusal) => {
  expect(() => compareWorkbooks(opened, encoded(["1", "2"]), encoded(["1", "3", "4"]), budget)).toThrow(refusal)
})
