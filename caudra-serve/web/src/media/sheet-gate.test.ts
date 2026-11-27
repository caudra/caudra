import { expect, test } from "bun:test"
import type { CfRuleInput, ClipboardCell, DefinedName, Link, Model } from "@ironcalc/wasm"

import { BROWSER_FORMULA_DEPTH, tooDeep } from "@/sheet/depth"
import { callerRefused, csvFields, gated, READ_LANGUAGES, READ_LOCALES, settingRefused, UNREAD_SETTINGS, type Refusal } from "./sheet-gate"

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

/** A cell of the engine's first sheet: its row, its column and what it holds. */
type Cell = [number, number, string]

/** Records each call the gate lets through, with the defined names `names` and one sheet holding
 * `cells`. */
class Engine {
  readonly calls: string[] = []
  locale = READ_LOCALE
  language = READ_LANGUAGE
  private readonly names: DefinedName[]
  private readonly cells: Cell[]
  constructor(names: DefinedName[] = [], cells: Cell[] = []) {
    this.names = names
    this.cells = cells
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
    return Int32Array.from(this.cells.filter((cell) => cell[1] === column).map(([row]) => row))
  }
  getCellContent(_sheet: number, row: number, column: number) {
    return this.cells.find((cell) => cell[0] === row && cell[1] === column)?.[2] ?? ""
  }
  getConditionalFormattingList() {
    return []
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

function open(names: DefinedName[] = [], cells: Cell[] = []) {
  const engine = new Engine(names, cells)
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

test("a defined name edited to call itself is kept from the engine when a cell calls it", () => {
  const { engine, model } = open([{ name: NAME, formula: SHALLOW_LAMBDA }], [[1, 1, CALLER]])
  expect(() => model.updateDefinedName(NAME, null, NAME, null, RECURSING)).toThrow()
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
