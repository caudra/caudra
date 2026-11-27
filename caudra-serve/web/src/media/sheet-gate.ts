import type { Area, CfRuleInput, ClipboardCell, Model } from "@ironcalc/wasm"

import { tooDeep } from "@/sheet/depth"

/** What a viewer refused to hand the engine, and why. */
export interface Refusal {
  text: string
  reason: string
}

const FORMULA_START = "="
/** What IronCalc's dialogs read before a message they show under the formula. */
const FORMULA_ERROR = "Formula: "
const CSV_FIELDS = /\r?\n|\t/

/** The text `cells` hold that IronCalc reads as formulas. */
function formulas(cells: Iterable<string>): string[] {
  return [...cells].filter((text) => text.startsWith(FORMULA_START))
}

/** Every text a value holds, at any depth: a conditional format's formulas among them. */
function texts(value: unknown): string[] {
  if (typeof value === "string") return [value]
  if (value instanceof Map) return [...value.values()].flatMap(texts)
  if (typeof value === "object" && value !== null) return Object.values(value).flatMap(texts)
  return []
}

/** `model` with each call that hands it formula text refused, before IronCalc parses the text,
 * while the text nests deeper than the browser's engine takes or can recurse: the call throws
 * and `refused` hears what and why. A defined name's dialog shows why under its formula instead,
 * and a completion only fails. Every other call goes to `model` unchanged. Renaming a sheet and
 * autofill hand it no new formula, so they keep each formula's depth. */
export function gated(model: Model, refused: (refusal: Refusal) => void): Model {
  const names = (replaced?: string, added?: readonly [string, string]) => {
    const kept = model.getDefinedNameList().filter(({ name }) => name !== replaced)
    return [...kept.map(({ name, formula }) => [name, formula] as const), ...(added ? [added] : [])]
  }
  /** Throws for the first of `candidates` past what the engine takes, heard by `refused` unless
   * `quiet`. */
  const check = (candidates: string[], within = names(), quiet = false) => {
    for (const text of candidates) {
      const reason = tooDeep(text, within)
      if (reason === null) continue
      if (!quiet) refused({ text, reason })
      throw new Error(`${FORMULA_ERROR}${reason}`)
    }
  }
  const checks: Partial<Record<keyof Model, (...args: never[]) => void>> = {
    setUserInput: (_sheet: number, _row: number, _column: number, input: string) => check(formulas([input])),
    setUserArrayFormula: (_sheet: number, _row: number, _column: number, _width: number, _height: number, formula: string) => check([formula]),
    getFormulaCompletion: (_sheet: number, _row: number, _column: number, formula: string) => check([formula], names(), true),
    pasteFromClipboard: (_sheet: number, _range: unknown, clipboard: Map<number, Map<number, ClipboardCell>>) =>
      check(formulas([...clipboard.values()].flatMap((row) => [...row.values()].map((cell) => cell.text)))),
    pasteCsvText: (_area: Area, csv: string) => check(formulas(csv.split(CSV_FIELDS))),
    isValidDefinedName: (name: string, _scope: number | null | undefined, formula: string) => check([formula], names(name, [name, formula]), true),
    newDefinedName: (name: string, _scope: number | null | undefined, formula: string) => check([formula], names(undefined, [name, formula]), true),
    updateDefinedName: (name: string, _scope: number | null | undefined, renamed: string, _renamedScope: number | null | undefined, formula: string) =>
      check([formula], names(name, [renamed, formula]), true),
    addConditionalFormatting: (_sheet: number, _range: string, rule: CfRuleInput) => check(texts(rule)),
    updateConditionalFormatting: (_sheet: number, _index: number, _range: string, rule: CfRuleInput) => check(texts(rule)),
  }
  return new Proxy(model, {
    get(target, property, receiver) {
      const value = Reflect.get(target, property, receiver)
      const gate = checks[property as keyof Model]
      if (gate === undefined || typeof value !== "function") return value
      return (...args: never[]) => {
        gate(...args)
        return Reflect.apply(value, target, args)
      }
    },
  })
}
