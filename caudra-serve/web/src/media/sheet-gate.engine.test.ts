import { beforeAll, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { getSupportedLocales, initSync, Model } from "@ironcalc/wasm"

import { READ_LANGUAGES, READ_LOCALES } from "./sheet-gate"

const WASM = "@ironcalc/wasm/wasm_bg.wasm"
const BOOK = "Book"
const TIMEZONE = "UTC"
/** A formula IronCalc reads as 3 only under a locale with `.` before decimals. */
const DECIMAL_POINT = "=1.5*2"
const DECIMAL_POINT_VALUE = "3"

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
