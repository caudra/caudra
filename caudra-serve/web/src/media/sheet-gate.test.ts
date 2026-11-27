import { expect, test } from "bun:test"
import type { CfRuleInput, ClipboardCell, DefinedName, Model } from "@ironcalc/wasm"

import { BROWSER_FORMULA_DEPTH } from "@/sheet/depth"
import { gated, type Refusal } from "./sheet-gate"

const DEEP = `=${Array.from({ length: BROWSER_FORMULA_DEPTH + 1 }, (_, index) => `A${index + 1}`).join("+")}`
const SHALLOW = "=A1+A2"
const RECURSING = "=LAMBDA(n,IF(n=0,0,1+X(n-1)))"
const NAME = "X"
const AREA = { sheet: 0, row: 1, column: 1, width: 1, height: 1 }
const FORMAT = { type: "Formula", format: {}, stop_if_true: false } as const

/** Records each call the gate lets through, with the defined names `names`. */
class Engine {
  readonly calls: string[] = []
  private readonly names: DefinedName[]
  constructor(names: DefinedName[] = []) {
    this.names = names
  }
  getDefinedNameList() {
    return this.names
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
  ["isValidDefinedName", (model, text) => model.isValidDefinedName(NAME, null, text), false],
  ["newDefinedName", (model, text) => model.newDefinedName(NAME, null, text), false],
  ["updateDefinedName", (model, text) => model.updateDefinedName(NAME, null, NAME, null, text), false],
  ["addConditionalFormatting", (model, text) => model.addConditionalFormatting(0, "A1:A2", rule(text)), true],
  ["updateConditionalFormatting", (model, text) => model.updateConditionalFormatting(0, 0, "A1:A2", rule(text)), true],
]

function open(names: DefinedName[] = []) {
  const engine = new Engine(names)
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
  expect(refusals.map(({ text }) => text)).toEqual(heard ? [DEEP] : [])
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
