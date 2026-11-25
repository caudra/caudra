import { mock } from "bun:test"
import type { ComponentProps } from "react"

import type { IronCalc } from "@ironcalc/workbook"
import type { SelectedView } from "@ironcalc/wasm"

type EngineProps = ComponentProps<typeof IronCalc>

const SHEETS = 2
const FIRST_CELL: SelectedView = { sheet: 0, row: 1, column: 1, range: [1, 1, 1, 1], top_row: 1, left_column: 1 }

/** A model the stand-in engine made: the bytes it came from, the edits made in it after, and the
 * cell selected. Its bytes are those it came from, then one per edit. */
export class StandInModel {
  readonly bytes: Uint8Array
  readonly edits: number[] = []
  view = FIRST_CELL
  private queued = 0

  constructor(bytes: Uint8Array) {
    this.bytes = bytes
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

  getSelectedView() {
    return this.view
  }

  getWorksheetsProperties() {
    return Array.from({ length: SHEETS }, () => ({}))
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
}

/** What the engine was given: the props of each draw, in order, the models it made, and how many
 * it freed. */
export const shownEngine: { draws: EngineProps[]; models: StandInModel[]; freed: number } = { draws: [], models: [], freed: 0 }

/** Stands in for IronCalc, whose wasm the test DOM cannot load: the engine
 * starts at once, a model keeps only its bytes, edits and selection, and a draw is only recorded. */
void mock.module("@ironcalc/workbook", () => ({
  init: async () => undefined,
  darkThemeVariables: {},
  Model: {
    fromBytes: (bytes: Uint8Array) => {
      const model = new StandInModel(bytes)
      shownEngine.models.push(model)
      return model
    },
  },
  IronCalc: (props: EngineProps) => {
    shownEngine.draws.push(props)
    return <div data-testid="engine" />
  },
}))
