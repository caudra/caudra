import { expect, test } from "bun:test"

import {
  type Cell,
  type Grid,
  HIDE_BELOW_MS,
  PREDICTION_OVERDUE_MS,
  PREDICTION_TIMEOUT_MS,
  type PredictEvent,
  type Predictor,
  SHOW_ABOVE_MS,
  shown,
  startPredictor,
  step,
  UNDERLINE_ABOVE_MS,
} from "@/terminal/predict"

const COLS = 20
const PROMPT = "$ "
const SLOW_MS = SHOW_ABOVE_MS + 1
const FAST_MS = HIDE_BELOW_MS - 1
const BETWEEN_MS = (SHOW_ABOVE_MS + HIDE_BELOW_MS) / 2
const BACKSPACE = "\x7f"
const ENTER = "\r"
const NOW = 1000

/** A shell's screen: one line holding a prompt and what it echoed. */
class Shell {
  line = PROMPT
  get cursor(): Cell {
    return { x: this.line.length, y: 0 }
  }
  get grid(): Grid {
    return { cols: COLS, char: ({ x, y }) => (y === 0 ? (this.line[x] ?? "") : "") }
  }
  echo(data: string) {
    this.line = data === BACKSPACE ? this.line.slice(0, -1) : this.line + data
  }
}

/** A terminal with a predictor, typing into `shell` with input numbered from one. */
class Rig {
  predictor: Predictor
  seq = 0
  readonly shell = new Shell()

  constructor(srtt = SLOW_MS) {
    this.predictor = step(startPredictor("adaptive"), { kind: "rtt", srtt })
  }

  send(event: PredictEvent) {
    this.predictor = step(this.predictor, event)
  }

  type(data: string, now = NOW) {
    for (const char of data === ENTER || data === BACKSPACE ? [data] : data) {
      this.seq++
      this.send({ kind: "typed", data: char, seq: this.seq, cursor: this.shell.cursor, grid: this.shell.grid, now })
    }
  }

  /** The server echoed every input so far, after the shell wrote `output`. */
  echoed(output: string) {
    if (output === BACKSPACE) this.shell.echo(output)
    else for (const char of output) this.shell.echo(char)
    this.send({ kind: "echoed", seq: this.seq, grid: this.shell.grid })
  }

  get text(): string {
    return shown(this.predictor, NOW)
      .map((cell) => cell.char)
      .join("")
  }
}

test("an epoch shows once the shell confirms one of its cells", () => {
  const rig = new Rig()
  rig.type("l")
  expect(rig.text).toBe("")
  rig.echoed("l")
  rig.type("s")
  expect(shown(rig.predictor, NOW)).toEqual([{ x: PROMPT.length + 1, y: 0, char: "s", underline: false }])
})

test("typing before the confirmation shows once it comes", () => {
  const rig = new Rig()
  rig.type("ec")
  rig.send({ kind: "echoed", seq: 1, grid: { cols: COLS, char: ({ x }) => (PROMPT + "e")[x] ?? "" } })
  expect(rig.text).toBe("c")
})

test("a password the shell does not echo drops its predictions and never shows", () => {
  const rig = new Rig()
  rig.type("secret")
  rig.echoed("")
  expect(rig.text).toBe("")
  expect(rig.predictor.cells).toEqual([])
  rig.type("x")
  expect(rig.text).toBe("")
})

test("a key the shell draws its own way, as vim's j, drops the epoch", () => {
  const rig = new Rig()
  rig.type("i")
  rig.echoed("i")
  rig.type("j")
  expect(rig.text).toBe("j")
  rig.echoed("")
  expect(rig.text).toBe("")
  expect(rig.predictor.cells).toEqual([])
})

test("backspace erases a predicted cell and the next character takes its place", () => {
  const rig = new Rig()
  rig.type("a")
  rig.echoed("a")
  rig.type("bc")
  rig.type(BACKSPACE)
  rig.type("d")
  expect(shown(rig.predictor, NOW).map(({ x, char }) => [x, char])).toEqual([
    [PROMPT.length + 1, "b"],
    [PROMPT.length + 2, "d"],
  ])
})

test("enter ends the epoch and prediction waits for its echo", () => {
  const rig = new Rig()
  rig.type("a")
  rig.echoed("a")
  rig.type(ENTER)
  rig.type("b")
  expect(rig.predictor.cells).toEqual([])
  rig.shell.line = PROMPT
  rig.echoed("")
  rig.type("c")
  expect(rig.predictor.cells.map((cell) => cell.char)).toEqual(["c"])
  expect(rig.text).toBe("")
})

test("nothing is predicted in the middle of a line or in the last column", () => {
  const middle = new Rig()
  middle.shell.line = PROMPT + "abc"
  middle.send({ kind: "typed", data: "x", seq: 1, cursor: { x: PROMPT.length, y: 0 }, grid: middle.shell.grid, now: NOW })
  expect(middle.predictor.cells).toEqual([])
  const last = new Rig()
  last.shell.line = PROMPT + "x".repeat(COLS - PROMPT.length - 1)
  last.type("y")
  expect(last.predictor.cells).toEqual([])
})

test.each([
  ["a paste", "pasted"],
  ["an arrow key", "\x1b[D"],
  ["a control key", "\x03"],
  ["a character past ASCII", "é"],
])("%s is not predicted", (_, data) => {
  const rig = new Rig()
  rig.seq++
  rig.send({ kind: "typed", data, seq: rig.seq, cursor: rig.shell.cursor, grid: rig.shell.grid, now: NOW })
  expect(rig.predictor.cells).toEqual([])
  expect(rig.predictor.waitFor).toBe(rig.seq)
})

test("a prediction that comes too late drops them all", () => {
  const rig = new Rig()
  rig.type("a")
  rig.echoed("a")
  rig.type("b")
  rig.send({ kind: "tick", now: NOW + PREDICTION_TIMEOUT_MS })
  expect(rig.text).toBe("b")
  rig.send({ kind: "tick", now: NOW + PREDICTION_TIMEOUT_MS + 1 })
  expect(rig.predictor.cells).toEqual([])
})

test("a slow round trip or an overdue prediction underlines", () => {
  const rig = new Rig()
  rig.type("a")
  rig.echoed("a")
  rig.type("b")
  expect(shown(rig.predictor, NOW + PREDICTION_OVERDUE_MS + 1)[0]!.underline).toBe(true)
  rig.send({ kind: "rtt", srtt: UNDERLINE_ABOVE_MS + 1 })
  expect(shown(rig.predictor, NOW)[0]!.underline).toBe(true)
})

test("resize drops every prediction", () => {
  const rig = new Rig()
  rig.type("a")
  rig.echoed("a")
  rig.type("b")
  rig.send({ kind: "resize" })
  expect(rig.predictor.cells).toEqual([])
})

test("adaptive shows past the upper round trip and hides only below the lower", () => {
  const rig = new Rig(FAST_MS)
  rig.type("a")
  rig.echoed("a")
  rig.type("b")
  expect(rig.text).toBe("")
  rig.send({ kind: "rtt", srtt: SLOW_MS })
  expect(rig.text).toBe("b")
  rig.send({ kind: "rtt", srtt: BETWEEN_MS })
  expect(rig.text).toBe("b")
  rig.send({ kind: "rtt", srtt: FAST_MS })
  expect(rig.text).toBe("")
})

test("always shows on a fast link and never predicts nothing", () => {
  const always = new Rig(FAST_MS)
  always.send({ kind: "setting", setting: "always" })
  always.type("a")
  always.echoed("a")
  always.type("b")
  expect(always.text).toBe("b")
  const never = new Rig()
  never.send({ kind: "setting", setting: "never" })
  never.type("a")
  expect(never.predictor.cells).toEqual([])
})

test.each([
  ["a running command", { kind: "prompt", state: "command" }],
  ["the alternate screen", { kind: "screen", alternate: true }],
] satisfies [string, PredictEvent][])("adaptive does not predict on %s", (_, event) => {
  const rig = new Rig()
  rig.send(event)
  rig.type("a")
  expect(rig.predictor.cells).toEqual([])
})
