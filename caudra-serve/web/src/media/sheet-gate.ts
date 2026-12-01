import type { Area, CfRuleInput, ClipboardCell, Link, Model } from "@ironcalc/wasm"

import { tooDeep } from "@/sheet/depth"

/** What a viewer refused to hand the engine, and why: a formula, or a regional setting. */
export type Refusal = { text: string; reason: string } | { setting: string }

const FORMULA_START = "="
/** The signs IronCalc reads a formula from too, when what follows is no number (model.rs:499-511). */
const SIGNS = ["+", "-"]
/** A number as IronCalc reads one after a sign (cast.rs:61-79), which leaves the text a value when
 * it is finite (number_format.rs:112-114). */
const NUMBER = /^\d*\.?\d+(?:[eE][+-]?\d+)?$/
/** What Rust's `str::trim` takes off each end of the text IronCalc reads a number from: the
 * White_Space property, which leaves U+FEFF, unlike JavaScript's `\s` and `Number`. */
const TRIMMED = /^\p{White_Space}+|\p{White_Space}+$/gu
/** What IronCalc's dialogs read before a message they show under the formula. */
const FORMULA_ERROR = "Formula: "
/** How IronCalc's clipboard reads CSV text (user_model/clipboard.rs:687-702): the csv crate's
 * defaults with tabs between fields. */
const FIELD_SEPARATOR = "\t"
const QUOTE = '"'
const RECORD_ENDS = new Set(["\r", "\n"])
/** What the csv crate drops from the start of the text it reads (csv-core 0.1.13 reader.rs:607-619). */
const BYTE_ORDER_MARK = "\uFEFF"
/** The columns and rows a sheet can hold. */
export const LAST_COLUMN = 16_384
export const LAST_ROW = 1_048_576
/** The rows a scan for formulas reads to time a row read: as many as the columns, so timing costs
 * a 64th of reading every row. */
const SAMPLED_ROWS = LAST_COLUMN
/** The longest part of another formula a refused name edit names. */
const SHOWN_CALLER = 60
const ELLIPSIS = "…"
/** The locales whose formulas IronCalc 0.9.1 reads as `tooDeep` does, with `.` before decimals and
 * `,` between arguments. A locale differs from another in how formulas read only by its decimal
 * separator (lexer/mod.rs:230-250 and 585, parser/mod.rs:398-408, parser/stringify.rs:442), and
 * every other locale it has takes `,` before decimals. */
export const READ_LOCALES: ReadonlySet<string> = new Set(["en", "en-GB"])
/** The languages whose booleans and errors IronCalc reads as `tooDeep` does (lexer/mod.rs:354-357
 * and 713). */
export const READ_LANGUAGES: ReadonlySet<string> = new Set(["en"])
/** Why a formula is refused while the workbook's regional settings are none `tooDeep` reads. */
export const UNREAD_SETTINGS = "the viewer checks formulas only under English settings with a decimal point"

type Definition = readonly [string, string]
/** A defined name's place: its name in capitals, as IronCalc finds it (model.rs:3749-3752), and the
 * sheet it belongs to, null for the workbook. */
type Slot = readonly [string, number | null]

/** Whether IronCalc reads `text`, typed into a cell, as a formula (model.rs:499-511): after `=`,
 * or after a sign when the rest is no plain number. A number with a currency, a percent or a date
 * after a sign counts as a formula here, which only checks more. */
function isFormula(text: string): boolean {
  if (text.startsWith(FORMULA_START)) return text.length > FORMULA_START.length
  const sign = SIGNS.find((candidate) => text.startsWith(candidate))
  if (sign === undefined) return false
  const rest = text.slice(sign.length)
  const number = rest.replace(TRIMMED, "")
  return rest.length > 0 && !(NUMBER.test(number) && Number.isFinite(Number(number)))
}

/** The text `cells` hold that IronCalc reads as formulas. */
function formulas(cells: Iterable<string>): string[] {
  return [...cells].filter(isFormula)
}

/** The fields of `read` as the csv crate reads them for IronCalc: after a leading byte order mark,
 * a field opening with `"` runs to the next lone `"`, holding tabs and line ends, with `""` read as
 * `"`; records end at `\r`, `\n` or both. Records whose field count differs from the first, which
 * IronCalc skips, are read too. */
export function csvFields(read: string): string[] {
  const csv = read.startsWith(BYTE_ORDER_MARK) ? read.slice(BYTE_ORDER_MARK.length) : read
  const fields: string[] = []
  let field = ""
  let quoted = false
  let fresh = true
  for (let at = 0; at < csv.length; at++) {
    const char = csv[at]
    if (quoted) {
      if (char !== QUOTE) field += char
      else if (csv[at + 1] === QUOTE) {
        field += QUOTE
        at++
      } else quoted = false
      continue
    }
    if (char === QUOTE && fresh) {
      quoted = true
      fresh = false
    } else if (char === FIELD_SEPARATOR || RECORD_ENDS.has(char)) {
      fields.push(field)
      field = ""
      fresh = true
    } else {
      field += char
      fresh = false
    }
  }
  fields.push(field)
  return fields
}

/** Every text a value holds, at any depth: a conditional format's formulas among them. */
function texts(value: unknown): string[] {
  if (typeof value === "string") return [value]
  if (value instanceof Map) return [...value.values()].flatMap(texts)
  if (typeof value === "object" && value !== null) return Object.values(value).flatMap(texts)
  return []
}

/** The cells of the sheet `sheet` that hold anything, by row and column, or the first past `most`
 * of them. IronCalc's wasm model answers no used range (worksheet.rs:683 `dimension` stays
 * inside), so the sheet is read a column at a time, each read walking every row the sheet holds,
 * until that takes as long as reading every row once, timed on `SAMPLED_ROWS` of them; then every
 * row is read instead. */
export function filledCells(model: Model, sheet: number, most = Infinity): [number, number][] {
  const sampled = performance.now()
  for (let row = 1; row <= SAMPLED_ROWS; row++) model.getFirstNonEmptyInRowAfterColumn(sheet, row, 0)
  const rowScanMs = ((performance.now() - sampled) * LAST_ROW) / SAMPLED_ROWS
  const cells: [number, number][] = []
  const started = performance.now()
  for (let column = 1; column <= LAST_COLUMN; column++) {
    for (const row of model.getRowsWithData(sheet, column)) {
      cells.push([row, column])
      if (cells.length > most) return cells
    }
    if (performance.now() - started > rowScanMs) return filledRows(model, sheet, most)
  }
  return cells
}

/** The cells of the sheet `sheet` that hold anything, read a row at a time. A row whose cells hold
 * only a style holds no formula (user_model/common.rs:2004-2021). */
function filledRows(model: Model, sheet: number, most: number): [number, number][] {
  const cells: [number, number][] = []
  for (let row = 1; row <= LAST_ROW && cells.length <= most; row++)
    if (model.getFirstNonEmptyInRowAfterColumn(sheet, row, 0) !== undefined)
      for (const column of model.getColumnsWithData(sheet, row)) cells.push([row, column])
  return cells
}

/** Every formula `model` holds in a cell, on every sheet. */
function cellFormulas(model: Model): string[] {
  return model.getWorksheetsProperties().flatMap((_sheet, index) =>
    filledCells(model, index)
      .map(([row, column]) => model.getCellContent(index, row, column))
      .filter(isFormula),
  )
}

/** Every formula `model` holds in a conditional format, on every sheet. */
function formatFormulas(model: Model): string[] {
  return model.getWorksheetsProperties().flatMap((_sheet, index) => texts(model.getConditionalFormattingList(index)))
}

/** Whether `text` spells `name` anywhere, in any case. IronCalc finds a name by its lower case
 * (model.rs:777-785); upper case is read too, so a letter whose cases map unevenly never hides it. */
function mentions(text: string, name: string): boolean {
  return text.toLowerCase().includes(name.toLowerCase()) || text.toUpperCase().includes(name.toUpperCase())
}

/** The names among `definitions` whose formulas reach `edited`, itself among them, by a spelling
 * in any case anywhere in their text, so a formula that names none of them is no different after
 * the edit. */
function reaching(edited: string, definitions: readonly Definition[]): string[] {
  const reached = new Set([edited.toLowerCase()])
  let grown = true
  while (grown) {
    grown = false
    for (const [name, formula] of definitions) {
      const key = name.toLowerCase()
      if (reached.has(key) || ![...reached].some((target) => mentions(formula, target))) continue
      reached.add(key)
      grown = true
    }
  }
  return [...reached]
}

/** Why a change to a defined name is refused, when `caller`, a formula that reaches the name, can't
 * run with it. */
export const callerRefused = (caller: string, reason: string) =>
  `with this change, ${caller.length > SHOWN_CALLER ? `${caller.slice(0, SHOWN_CALLER)}${ELLIPSIS}` : caller} can't run in the browser, because ${reason}`

/** Why the viewer kept its regional settings in place of `setting`. */
export const settingRefused = (setting: string) => `The viewer kept its regional settings, because it can't check formulas typed under "${setting}"`

/** `model` with each call that hands it formula text refused, before IronCalc parses the text,
 * while the text nests deeper than the browser's engine takes or can recurse, or the workbook's
 * regional settings read it otherwise than the check: the call throws and `refused` hears what
 * and why. A defined name's dialog shows why under its formula instead, and a completion only
 * fails. A change to a defined name is checked against every formula that can reach it, in cells,
 * names and conditional formats. A switch to regional settings the check can't read is refused
 * too. Every other call goes to `model` unchanged. Adding or renaming a sheet and editing a name
 * have IronCalc parse every formula again as it wrote it back, which `tooDeep` measured too
 * (new_empty.rs:176-185), and autofill hands it no new formula. */
export function gated(model: Model, refused: (refusal: Refusal) => void): Model {
  /** Whether IronCalc reads formulas under the workbook's regional settings as `tooDeep` does. Its
   * cells and defined names show their formulas in them too. */
  const readable = () => READ_LOCALES.has(model.getLocale()) && READ_LANGUAGES.has(model.getLanguage())
  /** The defined names, less the one at `replaced` and with `added`. */
  const names = (replaced?: Slot, added?: Definition): Definition[] => {
    const kept = model
      .getDefinedNameList()
      .filter(({ name, scope }) => replaced === undefined || name.toUpperCase() !== replaced[0] || (scope ?? null) !== replaced[1])
    return [...kept.map(({ name, formula }) => [name, formula] as const), ...(added ? [added] : [])]
  }
  /** Throws for the first of `candidates` past what the engine takes, heard by `refused` unless
   * `quiet`. */
  const check = (candidates: string[], within = names(), quiet = false) => {
    if (candidates.length === 0) return
    const read = readable()
    for (const text of candidates) {
      const reason = read ? tooDeep(text, within) : UNREAD_SETTINGS
      if (reason === null) continue
      if (!quiet) refused({ text, reason })
      throw new Error(`${FORMULA_ERROR}${reason}`)
    }
  }
  /** Throws when the name `name` of `scope`, defined as `added` in its place or left out, or a
   * formula that reaches either name, is past what the engine takes with the change. A rename
   * writes the new name where a cell formula names the old one alone, as in a lambda slot, though
   * neither in a call of it nor in names and conditional formats (model.rs:3759-3778,
   * stringify.rs:1306-1409), so a cell is measured with the new definition under either name, the
   * old one as spelled here, which IronCalc compares in lowercase. */
  const checkName = (name: string, scope: number | null | undefined, added?: Definition) => {
    if (!readable()) throw new Error(`${FORMULA_ERROR}${UNREAD_SETTINGS}`)
    const within = names(slot(name, scope), added)
    if (added !== undefined) check([added[1]], within, true)
    const inCells: Definition[] = added ? [...within, [name, added[1]]] : within
    const targets = [...reaching(name, within), ...(added ? reaching(added[0], within) : [])]
    const measure = (callers: string[], definitions: readonly Definition[]) => {
      for (const caller of callers) {
        if (!targets.some((target) => mentions(caller, target))) continue
        const reason = tooDeep(caller, definitions)
        if (reason !== null) throw new Error(`${FORMULA_ERROR}${callerRefused(caller, reason)}`)
      }
    }
    measure(cellFormulas(model), inCells)
    measure([...formatFormulas(model), ...within.map(([, formula]) => formula)], within)
  }
  /** Throws for a regional `setting` outside `read`, which the view hears of. */
  const keepSettings = (read: ReadonlySet<string>, setting: string) => {
    if (read.has(setting)) return
    refused({ setting })
    throw new Error(settingRefused(setting))
  }
  const slot = (name: string, scope: number | null | undefined): Slot => [name.toUpperCase(), scope ?? null]
  const checks: Partial<Record<keyof Model, (...args: never[]) => void>> = {
    setUserInput: (_sheet: number, _row: number, _column: number, input: string) => check(formulas([input])),
    setUserArrayFormula: (_sheet: number, _row: number, _column: number, _width: number, _height: number, formula: string) => check([formula]),
    setCellLink: (_sheet: number, _row: number, _column: number, _link: Link, label?: string | null) => check(formulas(label ? [label] : [])),
    getFormulaCompletion: (_sheet: number, _row: number, _column: number, formula: string) => check([formula], names(), true),
    pasteFromClipboard: (_sheet: number, _range: unknown, clipboard: Map<number, Map<number, ClipboardCell>>) =>
      check(formulas([...clipboard.values()].flatMap((row) => [...row.values()].map((cell) => cell.text)))),
    pasteCsvText: (_area: Area, csv: string) => check(formulas(csvFields(csv))),
    isValidDefinedName: (name: string, scope: number | null | undefined, formula: string) => check([formula], names(slot(name, scope), [name, formula]), true),
    newDefinedName: (name: string, scope: number | null | undefined, formula: string) => checkName(name, scope, [name, formula]),
    updateDefinedName: (name: string, scope: number | null | undefined, renamed: string, _renamedScope: number | null | undefined, formula: string) =>
      checkName(name, scope, [renamed, formula]),
    deleteDefinedName: (name: string, scope: number | null | undefined) => checkName(name, scope),
    addConditionalFormatting: (_sheet: number, _range: string, rule: CfRuleInput) => check(texts(rule)),
    updateConditionalFormatting: (_sheet: number, _index: number, _range: string, rule: CfRuleInput) => check(texts(rule)),
    setLocale: (locale: string) => keepSettings(READ_LOCALES, locale),
    setLanguage: (language: string) => keepSettings(READ_LANGUAGES, language),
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
