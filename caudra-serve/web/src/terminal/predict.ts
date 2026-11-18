import type { PromptState } from "@/terminal/signals"

/** When the page shows typing before the shell echoes it: as the round trip
 * warrants, always, or never. */
export type PredictSetting = "adaptive" | "always" | "never"
export const PREDICT_SETTINGS: readonly PredictSetting[] = ["adaptive", "always", "never"]
export const DEFAULT_PREDICT: PredictSetting = "adaptive"

/** A round trip past which adaptive prediction shows. */
export const SHOW_ABOVE_MS = 30
/** A round trip below which adaptive prediction hides again. */
export const HIDE_BELOW_MS = 20
/** A round trip past which shown predictions are underlined. */
export const UNDERLINE_ABOVE_MS = 80
/** A prediction this old is underlined whatever the round trip. */
export const PREDICTION_OVERDUE_MS = 1000
/** A prediction this old is wrong, and takes the others with it. */
export const PREDICTION_TIMEOUT_MS = 5000

const FIRST_PRINTABLE = 0x20
const LAST_PRINTABLE = 0x7e
const BACKSPACES = new Set(["\x7f", "\b"])
const BLANK = " "

/** A cell, by column and absolute buffer line. */
export interface Cell {
  x: number
  y: number
}

/** What prediction reads of the screen. */
export interface Grid {
  cols: number
  /** The character in a cell, `""` for an empty one. */
  char: (cell: Cell) => string
}

interface Prediction extends Cell {
  char: string
  seq: number
  epoch: number
  at: number
}

/** A prediction to draw over the screen. */
export interface Shown extends Cell {
  char: string
  underline: boolean
}

export interface Predictor {
  setting: PredictSetting
  srtt: number | null
  /** The round trip is long enough for adaptive prediction to show. */
  slow: boolean
  /** OSC 133 says the shell runs a command. */
  command: boolean
  alternate: boolean
  /** Each run of typing the predictor could follow; one that a key it
   * cannot follow ends starts hidden until the shell confirms a cell. */
  epoch: number
  /** The latest epoch the shell confirmed a cell of. */
  confirmed: number
  cells: Prediction[]
  /** Where the next typed character goes, while predictions are out. */
  next: Cell | null
  /** The latest input the server echoed. */
  echoed: number
  /** The screen is not one to predict on until the server echoed this. */
  waitFor: number
  typed: number
}

export type PredictEvent =
  | { kind: "typed"; data: string; seq: number; cursor: Cell; grid: Grid; now: number }
  /** The screen drew all the output the shell sent for input up to `seq`. */
  | { kind: "echoed"; seq: number; grid: Grid }
  | { kind: "rtt"; srtt: number }
  | { kind: "resize" }
  | { kind: "prompt"; state: PromptState | null }
  | { kind: "screen"; alternate: boolean }
  | { kind: "tick"; now: number }
  | { kind: "setting"; setting: PredictSetting }

export function startPredictor(setting: PredictSetting): Predictor {
  return {
    setting,
    srtt: null,
    slow: false,
    command: false,
    alternate: false,
    epoch: 0,
    confirmed: -1,
    cells: [],
    next: null,
    echoed: 0,
    waitFor: 0,
    typed: 0,
  }
}

/**
 * The next predictor, in the manner of mosh: printable ASCII typed at the end
 * of a line and Backspace on the same row are predicted, and the screen
 * judges each prediction once the server echoed its input. A cell that
 * matches confirms its epoch, one that does not, or one that comes too late,
 * drops every prediction, so a password or a program that draws its own way
 * shows nothing for long. Any other key ends the epoch, and prediction waits
 * until the server echoed it, when the screen shows where the shell is.
 */
export function step(predictor: Predictor, event: PredictEvent): Predictor {
  switch (event.kind) {
    case "typed":
      return typed({ ...predictor, typed: event.seq }, event)
    case "echoed":
      return echoed(predictor, event.seq, event.grid)
    case "rtt":
      return {
        ...predictor,
        srtt: event.srtt,
        slow: event.srtt > SHOW_ABOVE_MS || (predictor.slow && event.srtt >= HIDE_BELOW_MS),
      }
    case "resize":
      return dropped(predictor)
    case "prompt":
      return { ...predictor, command: event.state === "command" }
    case "screen":
      return { ...predictor, alternate: event.alternate }
    case "tick":
      return predictor.cells.some((cell) => event.now - cell.at > PREDICTION_TIMEOUT_MS) ? dropped(predictor) : predictor
    case "setting":
      return event.setting === "never" ? dropped({ ...predictor, setting: event.setting }) : { ...predictor, setting: event.setting }
  }
}

/** The predictions to draw now. */
export function shown(predictor: Predictor, now: number): Shown[] {
  const shows = predictor.setting === "always" || (predictor.setting === "adaptive" && predictor.slow)
  if (!shows) {
    return []
  }
  const slow = (predictor.srtt ?? 0) > UNDERLINE_ABOVE_MS
  return predictor.cells
    .filter((cell) => cell.epoch <= predictor.confirmed)
    .map(({ x, y, char, at }) => ({ x, y, char, underline: slow || now - at > PREDICTION_OVERDUE_MS }))
}

function predicting(predictor: Predictor): boolean {
  const paused = predictor.setting === "adaptive" && (predictor.command || predictor.alternate)
  return predictor.setting !== "never" && !paused && predictor.echoed >= predictor.waitFor
}

function typed(predictor: Predictor, event: Extract<PredictEvent, { kind: "typed" }>): Predictor {
  const { data, seq, cursor, grid, now } = event
  if (!predicting(predictor)) {
    return blind(predictor, seq)
  }
  if (BACKSPACES.has(data)) {
    const at = predictor.next ?? cursor
    if (at.x === 0) {
      return blind(predictor, seq)
    }
    const erased = { x: at.x - 1, y: at.y }
    return placed(predictor, { ...erased, char: BLANK, seq, epoch: predictor.epoch, at: now }, erased)
  }
  if (!printable(data)) {
    return blind(predictor, seq)
  }
  const at = predictor.next ?? (lineEndsAt(grid, cursor) ? cursor : null)
  if (at === null || at.x >= grid.cols - 1) {
    return blind(predictor, seq)
  }
  return placed(predictor, { ...at, char: data, seq, epoch: predictor.epoch, at: now }, { x: at.x + 1, y: at.y })
}

function placed(predictor: Predictor, prediction: Prediction, next: Cell): Predictor {
  const cells = predictor.cells.filter((cell) => cell.x !== prediction.x || cell.y !== prediction.y)
  return { ...predictor, cells: [...cells, prediction], next }
}

function echoed(predictor: Predictor, seq: number, grid: Grid): Predictor {
  let confirmed = predictor.confirmed
  const cells: Prediction[] = []
  for (const cell of predictor.cells) {
    if (cell.seq > seq) {
      cells.push(cell)
    } else if (sameChar(grid.char(cell), cell.char)) {
      confirmed = Math.max(confirmed, cell.epoch)
    } else {
      return dropped({ ...predictor, echoed: Math.max(predictor.echoed, seq) })
    }
  }
  return { ...predictor, echoed: Math.max(predictor.echoed, seq), confirmed, cells, next: cells.length === 0 ? null : predictor.next }
}

/** Ends the epoch on a key the predictor cannot follow, and waits for the
 * server to echo it. */
function blind(predictor: Predictor, seq: number): Predictor {
  return { ...predictor, epoch: predictor.epoch + 1, next: null, waitFor: seq }
}

/** Drops every prediction, and waits for the server to echo all typing. */
function dropped(predictor: Predictor): Predictor {
  return { ...predictor, cells: [], epoch: predictor.epoch + 1, next: null, waitFor: predictor.typed }
}

function printable(data: string): boolean {
  if (data.length !== 1) {
    return false
  }
  const code = data.charCodeAt(0)
  return code >= FIRST_PRINTABLE && code <= LAST_PRINTABLE
}

function lineEndsAt(grid: Grid, cursor: Cell): boolean {
  for (let x = cursor.x; x < grid.cols; x++) {
    if (!sameChar(grid.char({ x, y: cursor.y }), BLANK)) {
      return false
    }
  }
  return true
}

function sameChar(screen: string, predicted: string): boolean {
  return (screen === "" ? BLANK : screen) === predicted
}
