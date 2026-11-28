import { mock } from "bun:test"
import type { ComponentProps } from "react"

import type { IronCalc } from "@ironcalc/workbook"
import type { SelectedView } from "@ironcalc/wasm"

type EngineProps = ComponentProps<typeof IronCalc>
type Cell = { input: string; shown: string }

/** The sheets every stand-in workbook has, by name. */
export const STAND_IN_SHEETS = ["Q1", "Q2"]
const TRAP = "unreachable"
const STAND_IN_LOCALE = "en"
const STAND_IN_LANGUAGE = "en"
const FIRST_CELL: SelectedView = { sheet: 0, row: 1, column: 1, range: [1, 1, 1, 1], top_row: 1, left_column: 1 }

/** A model the stand-in engine made: the bytes it came from, the edits made in it after, the cells
 * a test filled, and the cell selected. Its bytes are those it came from, then one per edit. Once
 * `trapping`, a recalculation traps as a wasm engine out of stack does. */
export class StandInModel {
  readonly bytes: Uint8Array
  readonly edits: number[] = []
  readonly cells = new Map<string, Cell>()
  view = FIRST_CELL
  trapping = false
  forgotten = false
  private queued = 0

  constructor(bytes: Uint8Array) {
    this.bytes = bytes
  }

  evaluate() {
    if (this.trapping) throw new WebAssembly.RuntimeError(TRAP)
  }

  __destroy_into_raw() {
    this.forgotten = true
    return 0
  }

  /** What a person typing in a cell does: the edit joins the model and its queue of edits. */
  edit(value: number) {
    this.edits.push(value)
    this.queued++
  }

  flushSendQueue() {
    const queue = new Uint8Array(this.queued > 0 ? 2 : 1)
    this.queued = 0
    return queue
  }

  toBytes() {
    return new Uint8Array([...this.bytes, ...this.edits])
  }

  /** Fills the cell at `row` and `column` of the sheet `sheet`, as a workbook loaded with it would hold it. */
  fill(sheet: number, row: number, column: number, input: string, shown = input) {
    this.cells.set(`${sheet}:${row}:${column}`, { input, shown })
  }

  /** What a person entering `input` in a cell does: the cell holds it, uncomputed. */
  setUserInput(sheet: number, row: number, column: number, input: string) {
    this.fill(sheet, row, column, input)
  }

  getDefinedNameList() {
    return []
  }

  getLocale() {
    return STAND_IN_LOCALE
  }

  getLanguage() {
    return STAND_IN_LANGUAGE
  }

  setLocale(_locale: string) {}

  getCellContent(sheet: number, row: number, column: number) {
    return this.cells.get(`${sheet}:${row}:${column}`)?.input ?? ""
  }

  getFormattedCellValue(sheet: number, row: number, column: number) {
    return this.cells.get(`${sheet}:${row}:${column}`)?.shown ?? ""
  }

  getRowsWithData(sheet: number, column: number) {
    return Int32Array.from(this.filled(sheet).filter(([, , at]) => at === column).map(([, row]) => row))
  }

  getColumnsWithData(sheet: number, row: number) {
    return Int32Array.from(this.filled(sheet).filter(([, at]) => at === row).map(([, , column]) => column))
  }

  getSelectedView() {
    return this.view
  }

  getWorksheetsProperties() {
    return STAND_IN_SHEETS.map((name) => ({ name }))
  }

  setSelectedSheet(sheet: number) {
    this.view = { ...this.view, sheet }
  }

  setSelectedCell(row: number, column: number) {
    this.view = { ...this.view, row, column }
  }

  setSelectedRange(...range: SelectedView["range"]) {
    this.view = { ...this.view, range }
  }

  setTopLeftVisibleCell(top_row: number, left_column: number) {
    this.view = { ...this.view, top_row, left_column }
  }

  free() {
    shownEngine.freed++
  }

  private filled(sheet: number): number[][] {
    return [...this.cells.keys()].map((key) => key.split(":").map(Number)).filter(([at]) => at === sheet)
  }
}

/** What the engine was given: the props of each draw, in order, the models it made, how many it
 * freed, how many times its own Escape had it draw its grid again, and how many engines started. */
export const shownEngine: { draws: EngineProps[]; models: StandInModel[]; freed: number; escapes: number; started: number } = {
  draws: [],
  models: [],
  freed: 0,
  escapes: 0,
  started: 0,
}

/** Stands in for IronCalc's wasm, which the test DOM cannot load: every engine starts at once, and
 * a model keeps only its bytes, edits, cells and selection. */
void mock.module("../media/sheet-wasm", () => ({
  compileEngine: async () => ({}),
  engine: () => ({
    default: async () => {
      shownEngine.started++
    },
    Model: {
      fromBytes: (bytes: Uint8Array) => {
        const model = new StandInModel(bytes)
        shownEngine.models.push(model)
        return model
      },
    },
  }),
}))

/** Stands in for IronCalc's workbook, whose draw is only recorded, and recalculates the model as
 * IronCalc's draw reads its cells. Its grid takes keys on the element IronCalc's does. */
void mock.module("@ironcalc/workbook", () => ({
  darkThemeVariables: {},
  IronCalc: (props: EngineProps) => {
    shownEngine.draws.push(props)
    ;(props.model as unknown as StandInModel).evaluate()
    return (
      <div
        data-testid="engine"
        className="ic-workbook-container"
        onKeyDown={(event) => {
          if (event.key === "Escape") shownEngine.escapes++
        }}
      />
    )
  },
}))
