import { expect, mock, spyOn, test } from "bun:test"
import type { CfRuleInput, ClipboardCell, DefinedName, Link, Model } from "@ironcalc/wasm"

import { BROWSER_FORMULA_DEPTH, tooDeep } from "@/sheet/depth"
import { callerRefused, csvFields, filledCells, gated, LAST_COLUMN, LAST_ROW, READ_LANGUAGES, READ_LOCALES, settingRefused, UNREAD_SETTINGS, type Refusal } from "./sheet-gate"

const DEEP = `=${Array.from({ length: BROWSER_FORMULA_DEPTH + 1 }, (_, index) => `A${index + 1}`).join("+")}`
const SHALLOW = "=A1+A2"
const RECURSING = "=LAMBDA(n,IF(n=0,0,1+X(n-1)))"
const NAME = "X"
const AREA = { sheet: 0, row: 1, column: 1, width: 1, height: 1 }
const FORMAT = { type: "Formula", format: {}, stop_if_true: false } as const
const LINK = { type: "Url", url: "https://example.com" } as unknown as Link
const CALLER = `=${NAME}(1)`
const SHALLOW_LAMBDA = "=LAMBDA(n,n)"
/** What IronCalc's dialogs read before a message they show under the formula. */
const FORMULA_ERROR = "Formula: "
const READ_LOCALE = "en"
const READ_LANGUAGE = "en"
const DECIMAL_COMMA_LOCALE = "de"
const OTHER_LANGUAGE = "es"
const BYTE_ORDER_MARK = "\uFEFF"
/** White space to Rust's `str::trim` that JavaScript's `\s` and `Number` leave. */
const NEXT_LINE = "\u0085"
const RENAMED = "Y"
const LOWER_K = "k"
/** The Kelvin sign, whose lower case is `k` and whose upper case is itself. */
const KELVIN = "\u212A"
/** A name whose capitals, `MASS`, read in lowercase as another name. */
const ESZETT_NAME = "Maß"
const DEEP_CALLER = `${SHALLOW}${"+A1".repeat(BROWSER_FORMULA_DEPTH / 2)}`
/** How long the stand-in engine takes to read a row. */
const ROW_READ = 1
/** Cells at the sheet's corners, one row apart. */
const FAR_CELLS: Cell[] = [
  [1, 1, SHALLOW],
  [2, LAST_COLUMN, SHALLOW],
  [1_048_576, 2, SHALLOW],
]

/** A cell of the engine's first sheet: its row, its column and what it holds. */
type Cell = [number, number, string]

/** Records each call the gate lets through, with the defined names `names` and one sheet holding
 * `cells`. */
class Engine {
  readonly calls: string[] = []
  readonly reads = { columns: 0, rows: 0 }
  locale = READ_LOCALE
  language = READ_LANGUAGE
  private readonly names: DefinedName[]
  private readonly cells: Cell[]
  private readonly formats: string[]
  constructor(names: DefinedName[] = [], cells: Cell[] = [], formats: string[] = []) {
    this.names = names
    this.cells = cells
    this.formats = formats
  }
  getDefinedNameList() {
    return this.names
  }
  getLocale() {
    return this.locale
  }
  getLanguage() {
    return this.language
  }
  setLocale(locale: string) {
    this.calls.push("setLocale")
    this.locale = locale
  }
  setLanguage(language: string) {
    this.calls.push("setLanguage")
    this.language = language
  }
  getWorksheetsProperties() {
    return [{}]
  }
  getRowsWithData(_sheet: number, column: number) {
    this.reads.columns++
    return Int32Array.from(this.cells.filter((cell) => cell[1] === column).map(([row]) => row))
  }
  getColumnsWithData(_sheet: number, row: number) {
    return Int32Array.from(this.cells.filter((cell) => cell[0] === row).map(([, column]) => column))
  }
  getFirstNonEmptyInRowAfterColumn(_sheet: number, row: number, column: number) {
    this.reads.rows++
    return this.cells.find((cell) => cell[0] === row && cell[1] > column)?.[1]
  }
  getCellContent(_sheet: number, row: number, column: number) {
    return this.cells.find((cell) => cell[0] === row && cell[1] === column)?.[2] ?? ""
  }
  getConditionalFormattingList() {
    return this.formats.map((formula) => ({ range: "A1", rule: { type: "Formula", formula } }))
  }
  setCellLink() {
    this.calls.push("setCellLink")
  }
  deleteDefinedName() {
    this.calls.push("deleteDefinedName")
  }
  setUserInput() {
    this.calls.push("setUserInput")
  }
  setUserArrayFormula() {
    this.calls.push("setUserArrayFormula")
  }
  getFormulaCompletion() {
    this.calls.push("getFormulaCompletion")
    return { expecting: [], replace_from: 0 }
  }
  pasteFromClipboard() {
    this.calls.push("pasteFromClipboard")
  }
  pasteCsvText() {
    this.calls.push("pasteCsvText")
  }
  isValidDefinedName() {
    this.calls.push("isValidDefinedName")
  }
  newDefinedName() {
    this.calls.push("newDefinedName")
  }
  updateDefinedName() {
    this.calls.push("updateDefinedName")
  }
  addConditionalFormatting() {
    this.calls.push("addConditionalFormatting")
  }
  updateConditionalFormatting() {
    this.calls.push("updateConditionalFormatting")
  }
}

const clipboard = (text: string) => new Map([[1, new Map([[1, { text, style: {} } as unknown as ClipboardCell]])]])
const rule = (formula: string) => ({ ...FORMAT, formula }) as unknown as CfRuleInput

/** Each call that hands IronCalc text, given `text`, and whether the view hears of a refusal. */
const ENTRIES: [string, (model: Model, text: string) => unknown, boolean][] = [
  ["setUserInput", (model, text) => model.setUserInput(0, 1, 1, text), true],
  ["setUserArrayFormula", (model, text) => model.setUserArrayFormula(0, 1, 1, 1, 1, text), true],
  ["getFormulaCompletion", (model, text) => model.getFormulaCompletion(0, 1, 1, text, text.length), false],
  ["pasteFromClipboard", (model, text) => model.pasteFromClipboard(0, [1, 1, 1, 1], clipboard(text), false), true],
  ["pasteCsvText", (model, text) => model.pasteCsvText(AREA, `1\t2\n3\t${text}`), true],
  ["setCellLink", (model, text) => model.setCellLink(0, 1, 1, LINK, text), true],
  ["isValidDefinedName", (model, text) => model.isValidDefinedName(NAME, null, text), false],
  ["newDefinedName", (model, text) => model.newDefinedName(NAME, null, text), false],
  ["updateDefinedName", (model, text) => model.updateDefinedName(NAME, null, NAME, null, text), false],
  ["addConditionalFormatting", (model, text) => model.addConditionalFormatting(0, "A1:A2", rule(text)), true],
  ["updateConditionalFormatting", (model, text) => model.updateConditionalFormatting(0, 0, "A1:A2", rule(text)), true],
]

function open(names: DefinedName[] = [], cells: Cell[] = [], formats: string[] = []) {
  const engine = new Engine(names, cells, formats)
  const refusals: Refusal[] = []
  return { engine, refusals, model: gated(engine as unknown as Model, (refusal) => refusals.push(refusal)) }
}

test.each(ENTRIES)("%s hands the engine a formula within the bound", (name, call) => {
  const { engine, refusals, model } = open()
  call(model, SHALLOW)
  expect([engine.calls, refusals]).toEqual([[name], []])
})

test.each(ENTRIES)("%s keeps a formula past the bound from the engine", (_name, call, heard) => {
  const { engine, refusals, model } = open()
  expect(() => call(model, DEEP)).toThrow()
  expect(engine.calls).toEqual([])
  expect(refusals.map((refusal) => ("text" in refusal ? refusal.text : null))).toEqual(heard ? [DEEP] : [])
})

test.each(ENTRIES)("%s keeps every formula from the engine while the workbook's locale reads formulas otherwise than the check", (_name, call, heard) => {
  const { engine, refusals, model } = open()
  engine.locale = DECIMAL_COMMA_LOCALE
  expect(() => call(model, SHALLOW)).toThrow(`${FORMULA_ERROR}${UNREAD_SETTINGS}`)
  expect(engine.calls).toEqual([])
  expect(refusals.map((refusal) => ("reason" in refusal ? refusal.reason : null))).toEqual(heard ? [UNREAD_SETTINGS] : [])
})

test("deleting a defined name is kept from the engine while the workbook's language reads formulas otherwise than the check", () => {
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }])
  engine.language = OTHER_LANGUAGE
  expect(() => model.deleteDefinedName(NAME, null)).toThrow(`${FORMULA_ERROR}${UNREAD_SETTINGS}`)
  expect(engine.calls).toEqual([])
})

test.each([
  ["setLocale", (model: Model, setting: string) => model.setLocale(setting), [...READ_LOCALES], DECIMAL_COMMA_LOCALE],
  ["setLanguage", (model: Model, setting: string) => model.setLanguage(setting), [...READ_LANGUAGES], OTHER_LANGUAGE],
] as const)("%s reaches the engine only with a setting the check reads formulas under", (name, call, read, unread) => {
  const { engine, refusals, model } = open()
  for (const setting of read) call(model, setting)
  expect(() => call(model, unread)).toThrow(settingRefused(unread))
  expect([engine.calls, refusals]).toEqual([read.map(() => name), [{ setting: unread }]])
})

test("a call of a defined name that calls itself is kept from the engine", () => {
  const { engine, refusals, model } = open([{ name: NAME, formula: RECURSING }])
  expect(() => model.setUserInput(0, 1, 1, `=${NAME}(3)`)).toThrow()
  expect([engine.calls, refusals.length]).toEqual([[], 1])
})

test("a defined name whose new formula calls the name is kept from the engine", () => {
  const { engine, model } = open()
  expect(() => model.newDefinedName(NAME, null, RECURSING)).toThrow()
  expect(engine.calls).toEqual([])
})

test.each(["+1e999", "-1e999"])("a signed number past what IronCalc holds, %s, is checked as the formula IronCalc reads it as", (text) => {
  const { engine, model } = open()
  engine.locale = DECIMAL_COMMA_LOCALE
  expect(() => model.setUserInput(0, 1, 1, text)).toThrow(`${FORMULA_ERROR}${UNREAD_SETTINGS}`)
  expect(engine.calls).toEqual([])
})

test("a value that is no formula reaches the engine whatever it holds", () => {
  const { engine, model } = open()
  model.setUserInput(0, 1, 1, DEEP.slice(1))
  expect(engine.calls).toEqual(["setUserInput"])
})

test.each([
  ["a plus", `+${DEEP.slice(1)}`],
  ["a minus", `-${DEEP.slice(1)}`],
])("a formula IronCalc reads after %s is kept from the engine", (_sign, text) => {
  const { engine, model } = open()
  expect(() => model.setUserInput(0, 1, 1, text)).toThrow()
  expect(engine.calls).toEqual([])
})

test.each<[string, string, boolean]>([
  ["a byte order mark before it, which Rust's trim leaves, is checked as the formula IronCalc reads", `+${BYTE_ORDER_MARK}1`, true],
  ["a byte order mark after it, which Rust's trim leaves, is checked as the formula IronCalc reads", `-1${BYTE_ORDER_MARK}`, true],
  ["a next line before it, which Rust's trim takes off, reaches the engine as a value", `+${NEXT_LINE}1`, false],
])("a signed number with %s", (_name, text, formula) => {
  const { engine, model } = open()
  engine.locale = DECIMAL_COMMA_LOCALE
  if (formula) expect(() => model.setUserInput(0, 1, 1, text)).toThrow(`${FORMULA_ERROR}${UNREAD_SETTINGS}`)
  else model.setUserInput(0, 1, 1, text)
  expect(engine.calls).toEqual(formula ? [] : ["setUserInput"])
})

test.each(["-5", "+0.5", "-1e3"])("a signed number %s reaches the engine as a value", (text) => {
  const { engine, model } = open()
  model.setUserInput(0, 1, 1, text)
  expect(engine.calls).toEqual(["setUserInput"])
})

test.each([
  ["a tab and a line end", `"${DEEP.slice(0, 40)}\t${DEEP.slice(40, 80)}\r\n${DEEP.slice(80)}"`, `${DEEP.slice(0, 40)}\t${DEEP.slice(40, 80)}\r\n${DEEP.slice(80)}`],
  ["doubled quotes", `"=""a""&${DEEP.slice(1)}"`, `="a"&${DEEP.slice(1)}`],
])("a CSV field quoted around %s is read whole, as IronCalc reads it", (_held, field, decoded) => {
  expect(csvFields(`1\t${field}\n2\t3`)).toEqual(["1", decoded, "2", "3"])
  const { engine, model } = open()
  expect(() => model.pasteCsvText(AREA, `1\t${field}`)).toThrow()
  expect(engine.calls).toEqual([])
})

test("a CSV text that opens with a byte order mark is read past it, as the csv crate reads it", () => {
  expect(csvFields(`${BYTE_ORDER_MARK}${SHALLOW}\t1`)).toEqual([SHALLOW, "1"])
  const { engine, model } = open()
  expect(() => model.pasteCsvText(AREA, `${BYTE_ORDER_MARK}${DEEP}`)).toThrow()
  expect(engine.calls).toEqual([])
})

test("a rename that has a cell hand the new definition to a lambda slot by the old name is kept from the engine", () => {
  const edited = `=LAMBDA(n,n${"+1".repeat(BROWSER_FORMULA_DEPTH / 2)})`
  const caller = `${SHALLOW}${"+A1".repeat(BROWSER_FORMULA_DEPTH / 2)}+SUM(MAP(A1:A2,${NAME}))`
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }], [[1, 1, caller]])
  expect(() => model.updateDefinedName(NAME, null, RENAMED, null, edited)).toThrow(`${FORMULA_ERROR}${callerRefused(caller, tooDeep(caller, [[NAME, edited]])!)}`)
  expect(engine.calls).toEqual([])
})

test("a rename measures a cell with the new definition under the old name as spelled, which IronCalc compares in lowercase", () => {
  const edited = `=LAMBDA(n,n${"+1".repeat(BROWSER_FORMULA_DEPTH / 2)})`
  const caller = `${SHALLOW}${"+A1".repeat(BROWSER_FORMULA_DEPTH / 2)}+SUM(MAP(A1:A2,${ESZETT_NAME}))`
  const { engine, model } = open([{ name: ESZETT_NAME, formula: SHALLOW_LAMBDA }], [[1, 1, caller]])
  expect(() => model.updateDefinedName(ESZETT_NAME, null, RENAMED, null, edited)).toThrow(
    `${FORMULA_ERROR}${callerRefused(caller, tooDeep(caller, [[ESZETT_NAME, edited]])!)}`,
  )
  expect(engine.calls).toEqual([])
})

test.each([
  ["a cell that spells it with a letter whose cases map unevenly", `${DEEP_CALLER}+${KELVIN}(1)`],
  ["a conditional format", `${DEEP_CALLER.slice(1)}+${LOWER_K}(1)>0`],
])("a name edit is checked against %s that reaches it", (_caller, caller) => {
  const edited = `=LAMBDA(n,n${"+1".repeat(BROWSER_FORMULA_DEPTH / 2)})`
  const inFormat = !caller.startsWith("=")
  const { engine, model } = open([{ name: LOWER_K, formula: SHALLOW_LAMBDA }], inFormat ? [] : [[1, 1, caller]], inFormat ? [caller] : [])
  expect(() => model.updateDefinedName(LOWER_K, null, LOWER_K, null, edited)).toThrow(`${FORMULA_ERROR}${callerRefused(caller, tooDeep(caller, [[LOWER_K, edited]])!)}`)
  expect(engine.calls).toEqual([])
})

test.each([
  ["a column at a time while that is quicker than every row", ROW_READ, LAST_COLUMN, LAST_COLUMN],
  ["every row once reading the columns would take twice as long", (2 * LAST_ROW * ROW_READ) / LAST_COLUMN, LAST_COLUMN / 2 + 1, LAST_COLUMN + LAST_ROW],
])("a scan for formulas reads a sheet %s, finding every filled cell", (_way, columnRead, columnReads, rowReads) => {
  const engine = new Engine([], FAR_CELLS)
  spyOn(performance, "now").mockImplementation(() => engine.reads.rows * ROW_READ + engine.reads.columns * columnRead)
  expect(filledCells(engine as unknown as Model, 0).toSorted(([a, b], [c, d]) => a - c || b - d)).toEqual(FAR_CELLS.map(([row, column]) => [row, column]))
  expect(engine.reads).toEqual({ columns: columnReads, rows: rowReads })
  mock.restore()
})

test("a defined name edited to call itself is kept from the engine when a cell calls it", () => {
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }], [[1, 1, CALLER]])
  expect(() => model.updateDefinedName(NAME, null, NAME, null, RECURSING)).toThrow()
  expect(engine.calls).toEqual([])
})

test("a defined name edited to reach itself through _xlpm. in a lambda slot is kept from the engine when a cell calls it", () => {
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }], [[1, 1, CALLER]])
  expect(() => model.updateDefinedName(NAME, null, NAME, null, `=LAMBDA(n,MAP(n,_xlpm.${NAME}))`)).toThrow()
  expect(engine.calls).toEqual([])
})

test("a defined name edited deeper is kept from the engine, naming the cell it takes past the bound", () => {
  const edited = `=LAMBDA(n,n${"+1".repeat(BROWSER_FORMULA_DEPTH / 2)})`
  const caller = `${SHALLOW}${"+A1".repeat(BROWSER_FORMULA_DEPTH / 2)}+${NAME}(1)`
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }], [[1, 1, caller]])
  expect(() => model.updateDefinedName(NAME, null, NAME, null, edited)).toThrow(`${FORMULA_ERROR}${callerRefused(caller, tooDeep(caller, [[NAME, edited]])!)}`)
  expect(engine.calls).toEqual([])
})

test("editing a name replaces its definition in its own scope alone", () => {
  const { engine, model } = open([{ name: NAME, scope: 0, formula: RECURSING }], [[1, 1, CALLER]])
  expect(() => model.updateDefinedName(NAME, null, NAME, null, SHALLOW_LAMBDA)).toThrow()
  expect(engine.calls).toEqual([])
})

test("a defined name is left out only while no formula that named it can then recurse", () => {
  const holding = "=LET(X,LAMBDA(n,X(n)),X(1))"
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }], [[1, 1, holding]])
  expect(() => model.deleteDefinedName(NAME, null)).toThrow()
  expect(engine.calls).toEqual([])
})

test("a defined name no formula reaches is edited and left out", () => {
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }], [[1, 1, "=1+1"]])
  model.updateDefinedName(NAME, null, NAME, null, "=LAMBDA(n,n+1)")
  model.deleteDefinedName(NAME, null)
  expect(engine.calls).toEqual(["updateDefinedName", "deleteDefinedName"])
})
