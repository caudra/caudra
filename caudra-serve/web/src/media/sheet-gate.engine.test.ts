import { beforeAll, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { getSupportedLocales, initSync, Model } from "@ironcalc/wasm"

import { csvFields, gated, READ_LANGUAGES, READ_LOCALES } from "./sheet-gate"

const WASM = "@ironcalc/wasm/wasm_bg.wasm"
const BOOK = "Book"
const TIMEZONE = "UTC"
/** A formula IronCalc reads as 3 only under a locale with `.` before decimals. */
const DECIMAL_POINT = "=1.5*2"
const DECIMAL_POINT_VALUE = "3"
const BYTE_ORDER_MARK = "\uFEFF"
const SUM = "=1+1"
const IDENTITY = "LAMBDA(n,n)"
const OLD_NAME = "OLD"
const NEW_NAME = "NEW"
const OTHER_NAME = "OTHER"
/** What IronCalc reads a LAMBDA parameter's name after, and takes off any other name it writes back. */
const PARAMETER_PREFIX = "_xlpm."

beforeAll(() => {
  initSync({ module: readFileSync(require.resolve(WASM)) })
})

test("the check reads formulas under exactly the locales IronCalc reads a decimal point in", () => {
  const reading = getSupportedLocales().filter((locale) => {
    const model = new Model(BOOK, locale, TIMEZONE, [...READ_LANGUAGES][0])
    model.setUserInput(0, 1, 1, DECIMAL_POINT)
    const shown = model.getFormattedCellValue(0, 1, 1)
    model.free()
    return shown === DECIMAL_POINT_VALUE
  })
  expect(reading.toSorted()).toEqual([...READ_LOCALES].toSorted())
})

const englishModel = () => new Model(BOOK, [...READ_LOCALES][0], TIMEZONE, [...READ_LANGUAGES][0])

test("IronCalc reads pasted CSV text past a byte order mark, as csvFields does", () => {
  const model = englishModel()
  const csv = `${BYTE_ORDER_MARK}${SUM}`
  model.pasteCsvText({ sheet: 0, row: 1, column: 1, width: 1, height: 1 }, csv)
  expect([model.getCellContent(0, 1, 1), csvFields(csv)]).toEqual([SUM, [SUM]])
  model.free()
})

test("IronCalc writes a renamed name where a cell names it alone, and nowhere else", () => {
  const model = englishModel()
  model.newDefinedName(OLD_NAME, undefined, IDENTITY)
  model.newDefinedName(OTHER_NAME, undefined, `LAMBDA(n,MAP(n,${OLD_NAME}))`)
  model.setUserInput(0, 1, 1, `=MAP(B1:B2,${OLD_NAME})`)
  model.setUserInput(0, 2, 1, `=${OLD_NAME}(1)`)
  model.updateDefinedName(OLD_NAME, undefined, NEW_NAME, undefined, IDENTITY)
  expect([model.getCellContent(0, 1, 1), model.getCellContent(0, 2, 1), model.getDefinedNameList().find(({ name }) => name === OTHER_NAME)?.formula]).toEqual([
    `=MAP(B1:B2,${NEW_NAME})`,
    `=${OLD_NAME.toLowerCase()}(1)`,
    `LAMBDA(n,MAP(n,${OLD_NAME}))`,
  ])
  model.free()
})

test("IronCalc writes a name spelled with _xlpm. back without it, as the defined name it reads next", () => {
  const model = englishModel()
  model.newDefinedName(OLD_NAME, undefined, IDENTITY)
  model.newDefinedName(OTHER_NAME, undefined, `LAMBDA(n,MAP(n,${PARAMETER_PREFIX}${OLD_NAME}))`)
  expect(model.getDefinedNameList().find(({ name }) => name === OTHER_NAME)?.formula).toBe(`LAMBDA(n,MAP(n,${OLD_NAME}))`)
  model.free()
})

test("a name edit that reaches the name through _xlpm. in a lambda slot is kept from IronCalc, which goes on", () => {
  const engine = englishModel()
  const model = gated(engine, () => {})
  model.setUserInput(0, 1, 1, "1")
  model.newDefinedName(OLD_NAME, undefined, IDENTITY)
  model.setUserInput(0, 2, 1, `=${OLD_NAME}(A1)`)
  expect(() => model.updateDefinedName(OLD_NAME, undefined, OLD_NAME, undefined, `LAMBDA(n,MAP(n,${PARAMETER_PREFIX}${OLD_NAME}))`)).toThrow()
  engine.evaluate()
  expect([engine.getDefinedNameList().map(({ formula }) => formula), engine.getFormattedCellValue(0, 2, 1)]).toEqual([[IDENTITY], "1"])
  engine.free()
})
