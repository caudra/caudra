import { beforeAll, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { initSync, Model } from "@ironcalc/wasm"

import { filledCells } from "#web/media/sheet-gate"
import { cellKey, NUMBER_RECORD_BYTES } from "@/media/sheet"
import { compareBooks } from "@/sheet/compare"
import { bookSheets, COMPARE_BUDGET, compareWorkbooks, NO_EXACT_NUMBER, tooManyCells, tooManyResults } from "./sheet-read"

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
/** What `getCellType` answers for a number. */
const NUMBER_TYPE = 1

beforeAll(() => {
  initSync({ module: readFileSync(require.resolve(WASM)) })
})

/** The number each cell of `model`'s first sheet holds, as it shows it, for the server's exact ones
 * in a workbook whose numbers its formats show whole. */
function shownNumbers(model: Model): Map<string, number> {
  model.evaluate()
  return new Map(filledCells(model, SHEET).flatMap(([row, column]) =>
    model.getCellType(SHEET, row, column) === NUMBER_TYPE ? [[cellKey(SHEET, row, column), parseFloat(model.getFormattedCellValue(SHEET, row, column))] as const] : []))
}

/** `numbers` as the records the server sends. */
function records(numbers: ReadonlyMap<string, number>): Uint8Array {
  const view = new DataView(new ArrayBuffer(numbers.size * NUMBER_RECORD_BYTES))
  ;[...numbers].forEach(([key, value], index) => {
    const [sheet, row, column] = key.split(":").map(Number)
    const at = index * NUMBER_RECORD_BYTES
    view.setUint32(at, sheet, true)
    view.setInt32(at + 4, row, true)
    view.setInt32(at + 8, column, true)
    view.setFloat64(at + 12, value, true)
  })
  return new Uint8Array(view.buffer)
}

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

  const [diff] = compareBooks(bookSheets(old, shownNumbers(old)), bookSheets(next, shownNumbers(next)), "both")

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
  const [diff] = compareBooks(bookSheets(old, shownNumbers(old)), bookSheets(next, shownNumbers(next)), "values")
  expect([diff.cells, diff.formats?.count]).toEqual([[], 1])
  old.free()
  next.free()
})

test("a result past the digits shown compares by the exact number the server computed", () => {
  const [old, next] = [one("=1/3", TWO_DECIMALS), one("=1/3", TWO_DECIMALS)]
  const exactly = (value: number) => new Map([[cellKey(SHEET, 1, 1), value]])
  const [diff] = compareBooks(bookSheets(old, exactly(0.1 + 0.2)), bookSheets(next, exactly(0.3)), "values")
  expect(diff.cells.map(({ cell, before, after }) => [cell, before.shown, after.value])).toEqual([["A1", "0.30000000000000004", "0.3"]])
  old.free()
  next.free()
})

/** A workbook whose first sheet holds `inputs` down column A. */
function column(inputs: readonly string[]): Model {
  const model = new Model(BOOK, LOCALE, TIMEZONE, LANGUAGE)
  inputs.forEach((input, index) => model.setUserInput(SHEET, index + 1, 1, input))
  return model
}

test("a logical value and the text that reads as it compare as different values", () => {
  const [old, next] = [column(["=A2", "TRUE"]), column(["=A2", "'TRUE"])]
  const [diff] = compareBooks(bookSheets(old, shownNumbers(old)), bookSheets(next, shownNumbers(next)), "values")
  expect(diff.cells.map(({ cell, before, after }) => [cell, before.shown, after.value])).toEqual([["A1", "TRUE (boolean)", "TRUE (text)"], ["A2", "TRUE (boolean)", "TRUE (text)"]])
  old.free()
  next.free()
})

test("a number the server sent no exact value for is refused", () => {
  const model = one("1.2", null)
  expect(() => bookSheets(model, new Map())).toThrow(NO_EXACT_NUMBER)
  model.free()
})

/** `model` as the server converts it, its numbers exact as `numbers` says, else as it shows them. */
function converted(model: Model, numbers: ReadonlyMap<string, number> = new Map()) {
  const exact = new Map([...shownNumbers(model), ...numbers])
  const bytes = model.toBytes()
  model.free()
  return { bytes, numbers: records(exact) }
}

const tracked = (opened: Model[]) => (encoded: Uint8Array) => {
  const read = Model.fromBytes(encoded, LANGUAGE)
  opened.push(read)
  return read
}

test("a workbook only one side holds compares as added, and every workbook opened is freed", () => {
  const opened: Model[] = []
  const [diff] = compareWorkbooks(tracked(opened), null, converted(budget("10")))

  expect([diff.old, diff.cells.map(({ cell, change }) => `${cell} ${change}`)]).toEqual([null, ["A1 added", "B1 added", "C1 added", "D1 added"]])
  expect(opened).toHaveLength(1)
  for (const read of opened) expect(() => read.toBytes()).toThrow()
})

test("the exact numbers the server sends decide which values changed", () => {
  const total = cellKey(SHEET, 1, 3)
  const [diff] = compareWorkbooks(tracked([]), converted(budget("10")), converted(budget("10"), new Map([[total, 30 + 2 ** -48]])))
  expect(diff.cells.map(({ cell, before, after }) => [cell, before.shown, after.value])).toEqual([["C1", "30", String(30 + 2 ** -48)]])
})

test.each([
  ["filled cells in a workbook", { ...COMPARE_BUDGET, cells: 2 }, tooManyCells(2)],
  ["cells, rows and columns in the result", { ...COMPARE_BUDGET, results: 2 }, tooManyResults(2)],
] as const)("a comparison past its budget of %s is refused with why", (_, budget, refusal) => {
  expect(() => compareWorkbooks(tracked([]), converted(column(["1", "2"])), converted(column(["1", "3", "4"])), budget)).toThrow(refusal)
})
