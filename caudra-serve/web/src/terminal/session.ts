import { FitAddon } from "@xterm/addon-fit"
import { ImageAddon } from "@xterm/addon-image"
import { Unicode11Addon } from "@xterm/addon-unicode11"
import { WebglAddon } from "@xterm/addon-webgl"
import { Terminal as XTerm, type IDisposable, type IFunctionIdentifier, type ILink, type IMarker } from "@xterm/xterm"
import { getNonce } from "get-nonce"

import type { TerminalSize } from "@/terminal/api"
import type { PlacedMark, ScreenMark } from "@/terminal/link"
import { fileLinks, lineText, type FileRef } from "@/terminal/file-links"
import { DEFAULT_PREDICT, type Grid, type PredictEvent, type PredictSetting, shown as predicted, startPredictor, step } from "@/terminal/predict"
import { extraKeyBytes, isLatch, LATCHES, withAlt, withControl, withFn, type KeyRowKey, type Latch } from "#web/terminal/extra-keys"
import { linkHandler, type OpenWindow } from "#web/terminal/links"
import { coreMouseService, drawOnlyWhileShown, measuredSize, renderService } from "#web/terminal/measure"
import { attachOsc, capabilityAnswers, clipboardAnswer, PromptMarks, type OscTerminator, type TerminalSignals } from "#web/terminal/osc"
import { PredictionOverlay } from "#web/terminal/overlay"
import { pageRenderer } from "#web/terminal/renderer"
import { cellAt, cellBox, spanning, wordAt, type CellBox, type ScreenGeometry, type Span } from "#web/terminal/selection"
import { attachTouch, REDUCED_MOTION, reportsWheel, SCREEN, scrollsBack, turnWheel, type ButtonAction, type Point, type TouchButton, type TouchSelection } from "#web/terminal/touch"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", monospace'
const SCROLLBACK_LINES = 5000
const STYLE_TAG = "style"
const NONCE_ATTRIBUTE = "nonce"
const ISOLATE = "isolate"
/** Emoji take two cells, as they do in the shell's own idea of widths. */
const UNICODE_VERSION = "11"
/** The megabytes of decoded pictures each terminal keeps, oldest dropped
 * first, well under the addon's 128 since every tab keeps its own. */
const IMAGE_STORAGE_MB = 16
/** How often a terminal ages its predictions and reads the round trip. */
const PREDICT_TICK_MS = 250
const ALTERNATE_BUFFER = "alternate"
/** Keeps a touch keyboard's suggestions out of what is typed. xterm's field
 * already turns off its corrections, capitals and spelling. */
const AUTOCOMPLETE = "autocomplete"
const OFF = "off"
const NOTHING = new Uint8Array(0)
/** The key code of a key a keyboard app types into the field, as Android's do for every key. */
const IME_KEY_CODE = 229
const DELETE_BACKWARD = "deleteContentBackward"
const INSERT_TEXT = "insertText"
const DELETE = "\x7f"
const PRIVATE_STATUS = { prefix: "?", final: "n" }
const SCHEME_QUERY = 996
const SCHEME_MODE = 2031
const SCHEME_REPORT = { dark: "\x1b[?997;1n", light: "\x1b[?997;2n" } as const
const MINIMUM_CONTRAST = { dark: 1, light: 4.5 }
const LIGHT_INK = "#0a0a0a"
const LIGHT_PAPER = "#ffffff"
const THEMES = {
  dark: {},
  light: {
    background: LIGHT_PAPER, foreground: LIGHT_INK, cursor: LIGHT_INK, cursorAccent: LIGHT_PAPER,
    selectionBackground: "#c3dafa", selectionForeground: LIGHT_INK,
    black: LIGHT_INK, red: "#982020", green: "#245d30", yellow: "#735000",
    blue: "#174994", magenta: "#752a79", cyan: "#0b595e", white: "#595959",
    brightBlack: "#484848", brightRed: "#b82f32", brightGreen: "#327640", brightYellow: "#866009",
    brightBlue: "#2466ba", brightMagenta: "#964098", brightCyan: "#147178", brightWhite: "#737373",
  },
}
const QUERY_CSIS: IFunctionIdentifier[] = [
  { final: "c" },
  { prefix: ">", final: "c" },
  { prefix: "=", final: "c" },
  { final: "n" },
  PRIVATE_STATUS,
  { intermediates: "$", final: "p" },
  { prefix: "?", intermediates: "$", final: "p" },
  { prefix: ">", final: "q" },
]
const SETTING_QUERY: IFunctionIdentifier = { intermediates: "$", final: "q" }
/** XTGETTCAP, which asks for terminfo capabilities by name. */
const CAPABILITY_QUERY: IFunctionIdentifier = { intermediates: "+", final: "q" }
/** The palette, foreground, background and cursor colours. */
const COLOUR_OSCS = [4, 10, 11, 12]
const QUERY_MARK = "?"
const OFF_LATCH = "off"
/** Held for the next key only. */
const ONCE_LATCH = "once"
const LOCKED_LATCH = "locked"
/** xterm's `CoreMouseButton.LEFT` and `WHEEL`, and its `CoreMouseAction`s for the wheel's sideways turns and the
 * button's press, drag and release. */
const LEFT_BUTTON = 0
const WHEEL_BUTTON = 4
const WHEEL_LEFT = 2
const WHEEL_RIGHT = 3
const BUTTON_ACTIONS: Record<ButtonAction, number> = { press: 1, drag: 32, release: 0 }
const NO_MOUSE = "none"

type LatchState = typeof OFF_LATCH | typeof ONCE_LATCH | typeof LOCKED_LATCH

interface SessionOptions {
  appearance?: keyof typeof THEMES
  fontSize: number
  fontFamily?: string
  predict?: PredictSetting
  /** Types a keyboard app's keys from their input events instead of xterm's field timer. */
  keyboardAppKeys?: boolean
  /** A long press selects the word under the finger, a tap clears the selection, and a change of rows keeps it. */
  touchSelects?: boolean
  /** Reports `OSC 52` through XTGETTCAP's `Ms`, so programs such as Neovim copy and paste through
   * it, and answers a clipboard read the host refuses with an empty clipboard, so they never wait. */
  advertisesClipboard?: boolean
  /** A sideways drag turns the wheel sideways for a program that takes wheel reports, and sends
   * Left or Right arrows on the alternate screen otherwise. */
  touchScrollsSideways?: boolean
}

type InputSequence = number | null | void

interface KeptSelection {
  span: Span
  cols: number
  first: IMarker
}

/** Which end of the selection a handle holds. */
export type SelectionEnd = "start" | "end"

export interface TerminalSessionHost extends Omit<TerminalSignals, "prompt" | "clipboard" | "clipboardQuery"> {
  /** The link's sequence for this input, if accepted. */
  input: (data: string, binary: boolean) => InputSequence | Promise<InputSequence>
  resize: (size: TerminalSize) => void
  fontSizeSettled: (size: number) => void
  /** Whether Ctrl is held and whether it stays locked past the next key. */
  controlHeld: (held: boolean, locked: boolean) => void
  /** Only a key row with Alt says it. */
  altHeld?: (held: boolean, locked: boolean) => void
  fnHeld?: (held: boolean, locked: boolean) => void
  /** A long press selected a word, or pressed the mouse button of a program that takes the mouse, where `touchSelects`. */
  longPressed?: () => void
  clipboard: (text: string, source: "osc" | "selection") => void
  /** The clipboard's text for a program that asked to read `targets`, or `null` to refuse, which
   * leaves it unanswered unless `advertisesClipboard`. */
  clipboardRead?: (targets: string) => Promise<string | null>
  openUrl: OpenWindow
  openFile: (file: FileRef) => void
  rtt: () => number | null
}

export type TerminalSession = ReturnType<typeof openTerminalSession>

/** xterm adds `<style>` elements of its own as it opens, and as it falls
 * back to its DOM renderer. Each gets the page's style nonce while `build`
 * runs, so the page's policy admits them and still no inline style without
 * it. */
function withStyleNonce(build: () => void) {
  const nonce = getNonce()
  const create = document.createElement
  document.createElement = function (this: Document, tag: string, options?: ElementCreationOptions) {
    const created = create.call(this, tag, options)
    if (nonce !== undefined && tag.toLowerCase() === STYLE_TAG) {
      created.setAttribute(NONCE_ATTRIBUTE, nonce)
    }
    return created
  } as typeof document.createElement
  try {
    build()
  } finally {
    document.createElement = create
  }
}

/** Draws the screen on the GPU where the page chose to, and with xterm's DOM
 * renderer otherwise. */
function drawWithWebgl(xterm: XTerm) {
  if (pageRenderer.current() !== "webgl") {
    return
  }
  try {
    const webgl = new WebglAddon()
    webgl.onContextLoss(() => {
      pageRenderer.failed()
      withStyleNonce(() => webgl.dispose())
    })
    xterm.loadAddon(webgl)
  } catch (error) {
    pageRenderer.failed()
    console.debug("Caudra draws the terminal without WebGL", error)
  }
}

/** A file named in the output opens on a click with Ctrl, or Cmd on a Mac,
 * held, so a plain click still selects text. */
function opensFiles(event: MouseEvent): boolean {
  return event.ctrlKey || event.metaKey
}

function registerFiles(xterm: XTerm, openFile: (file: FileRef) => void) {
  return xterm.registerLinkProvider({
    provideLinks: (y, provide) => {
      const line = xterm.buffer.active.getLine(y - 1)
      if (line === undefined) return provide(undefined)
      const { text, cells } = lineText(line, xterm.cols)
      const links = fileLinks(text).map((found): ILink => {
        const decorations = { pointerCursor: false, underline: false }
        return {
          range: { start: { x: cells[found.start]! + 1, y }, end: { x: cells[found.end - 1]! + 1, y } },
          text: text.slice(found.start, found.end),
          decorations,
          hover: (event) => {
            decorations.pointerCursor = decorations.underline = opensFiles(event)
          },
          activate: (event) => {
            if (opensFiles(event)) openFile(found)
          },
        }
      })
      provide(links.length > 0 ? links : undefined)
    },
  })
}

/** A keyboard app's key reaches the field as keydown 229 before its text does. xterm reads the
 * field on a timer that can run before the text lands, and ignores the text's own input event after
 * any other keydown, such as Shift's, so the key is lost, and keys that come faster than the field
 * send its text again. Outside a composition the 229 never reaches xterm, and each input event's
 * text is typed here once. A suggestion that replaces letters selects them and deletes once, so a
 * delete erases every character it selected. */
function typeKeyboardAppKeys(element: HTMLElement, xterm: XTerm): () => void {
  let composing = false
  let skipped = 0
  let erasing = 1
  const keydown = (event: KeyboardEvent) => {
    if (event.keyCode !== IME_KEY_CODE || event.isComposing || composing) {
      skipped = 0
      return
    }
    skipped++
    event.stopPropagation()
  }
  const beforeInput = (event: Event) => {
    const field = event.target as HTMLTextAreaElement
    erasing = Math.max(1, Array.from(field.value.slice(field.selectionStart, field.selectionEnd)).length)
  }
  const input = (event: Event) => {
    if (skipped === 0) return
    skipped--
    const { inputType, data } = event as InputEvent
    if (inputType === DELETE_BACKWARD) xterm.input(DELETE.repeat(erasing), true)
    else if (inputType === INSERT_TEXT && data) xterm.input(data, true)
    else return
    event.stopPropagation()
  }
  const started = () => {
    composing = true
  }
  const ended = () => {
    composing = false
  }
  const listeners = [["keydown", keydown], ["beforeinput", beforeInput], ["input", input], ["compositionstart", started], ["compositionend", ended]] as const
  for (const [type, listener] of listeners) element.addEventListener(type, listener as EventListener, true)
  return () => {
    for (const [type, listener] of listeners) element.removeEventListener(type, listener as EventListener, true)
  }
}

/** Leaves unanswered, while `replaying`, the queries xterm answers: device attributes, status and
 * mode reports, the program's version, colours and settings. A replay's queries were answered long
 * ago, and an answer now would reach whatever reads the terminal then. */
function quietQueries(xterm: XTerm, replaying: () => boolean): IDisposable[] {
  const { parser } = xterm
  return [
    ...QUERY_CSIS.map((query) => parser.registerCsiHandler(query, replaying)),
    parser.registerDcsHandler(SETTING_QUERY, replaying),
    ...COLOUR_OSCS.map((osc) => parser.registerOscHandler(osc, (data) => data.includes(QUERY_MARK) && replaying())),
  ]
}

export function openTerminalSession(element: HTMLElement, options: SessionOptions, host: TerminalSessionHost) {
  const fontFamily = options.fontFamily ?? FONT_FAMILY
  let appearance = options.appearance ?? "dark"
  const xterm = new XTerm({
    theme: THEMES[appearance],
    minimumContrastRatio: MINIMUM_CONTRAST[appearance],
    cursorBlink: !matchMedia(REDUCED_MOTION).matches,
    fontFamily,
    fontSize: options.fontSize,
    scrollback: SCROLLBACK_LINES,
    allowProposedApi: true,
    macOptionClickForcesSelection: true,
    rightClickSelectsWord: false,
    linkHandler: linkHandler(host.openUrl, host.openFile),
  })
  const files = registerFiles(xterm, host.openFile)
  xterm.loadAddon(new Unicode11Addon())
  xterm.unicode.activeVersion = UNICODE_VERSION
  xterm.loadAddon(new ImageAddon({ storageLimit: IMAGE_STORAGE_MB }))
  const fit = new FitAddon()
  xterm.loadAddon(fit)
  // xterm's layers stack up to z-index 11, and WebGL's link layer is a full-size canvas that takes pointers, so
  // without a stacking context of their own they would cover what the page draws after the element.
  element.style.isolation = ISOLATE
  withStyleNonce(() => xterm.open(element))
  drawOnlyWhileShown(xterm)
  drawWithWebgl(xterm)
  element.style.setProperty("--terminal-font", fontFamily)
  element.style.setProperty("--terminal-font-size", `${options.fontSize}px`)
  let predictor = startPredictor(options.predict ?? DEFAULT_PREDICT)
  const overlay = new PredictionOverlay(xterm)
  const predict = (event: PredictEvent) => {
    predictor = step(predictor, event)
    overlay.draw(predicted(predictor, performance.now()))
  }
  const grid: Grid = {
    get cols() {
      return xterm.cols
    },
    char: ({ x, y }) => xterm.buffer.active.getLine(y)?.getCell(x)?.getChars() ?? "",
  }
  let generation = 0
  const predictTyped = (data: string, seq: InputSequence) => {
    if (typeof seq !== "number") return
    const buffer = xterm.buffer.active
    const cursor = { x: buffer.cursorX, y: buffer.baseY + buffer.cursorY }
    predict({ kind: "typed", data, seq, cursor, grid, now: performance.now() })
  }
  const send = (data: string, binary: boolean) => {
    const generationSent = generation
    const result = host.input(data, binary)
    if (!(result instanceof Promise)) {
      predictTyped(data, result)
      return
    }
    void result.then((seq) => {
      // A bridge reply can arrive after a reset, its echo, or the reply to a newer key.
      if (typeof seq !== "number" || !Number.isSafeInteger(seq)) return
      if (generationSent === generation && seq > Math.max(predictor.echoed, predictor.typed)) predictTyped(data, seq)
    })
  }
  const latches: Record<Latch, LatchState> = { Control: OFF_LATCH, Alt: OFF_LATCH, Fn: OFF_LATCH }
  const told = { Control: host.controlHeld, Alt: host.altHeld, Fn: host.fnHeld }
  const setLatch = (latch: Latch, state: LatchState) => {
    latches[latch] = state
    told[latch]?.(state !== OFF_LATCH, state === LOCKED_LATCH)
  }
  const held = (latch: Latch) => latches[latch] !== OFF_LATCH
  const releaseAll = () => {
    for (const latch of LATCHES) setLatch(latch, OFF_LATCH)
  }
  const keyed = xterm.onData((data) => {
    const typed = held("Fn") ? withFn(data, { applicationCursor: xterm.modes.applicationCursorKeysMode }) : data
    const controlled = held("Control") ? withControl(typed) : typed
    send(held("Alt") ? withAlt(controlled) : controlled, false)
    for (const latch of LATCHES) if (latches[latch] === ONCE_LATCH) setLatch(latch, OFF_LATCH)
  })
  const binary = xterm.onBinary((data) => send(data, true))
  const copied = xterm.onSelectionChange(() => {
    const selection = xterm.getSelection()
    if (selection !== "") host.clipboard(selection, "selection")
  })
  // Off from a reset until the replay that follows it ends, so a replay fires no side effect again.
  let live = true
  // From where the replay holds output no page received, whose queries still wait for an answer.
  let answering = false
  let reportsChanges = false
  const report = () => void host.input(SCHEME_REPORT[appearance], false)
  const handlers = [
    xterm.parser.registerCsiHandler(PRIVATE_STATUS, (params) => {
      if (params.length !== 1 || params[0] !== SCHEME_QUERY) return false
      report()
      return true
    }),
    ...["h", "l"].map((final) => xterm.parser.registerCsiHandler({ prefix: "?", final }, (params) => {
      if (params.includes(SCHEME_MODE)) reportsChanges = final === "h"
      return false
    })),
    xterm.parser.registerEscHandler({ final: "c" }, () => {
      reportsChanges = false
      return false
    }),
    ...(options.advertisesClipboard
      ? [xterm.parser.registerDcsHandler(CAPABILITY_QUERY, (data) => {
          const answers = capabilityAnswers(data)
          if ((live || answering) && answers !== "") void host.input(answers, false)
          return true
        })]
      : []),
    // xterm tries the newest handler first, so replay swallows even the scheme query.
    ...quietQueries(xterm, () => !live && !answering),
  ]
  const prompts = new PromptMarks()
  /** Answers a live query into the stream that asked, as the host reads the clipboard for it. */
  const answerClipboard = async (read: (targets: string) => Promise<string | null>, targets: string, terminator: Promise<OscTerminator>) => {
    const generationAsked = generation
    const [text, ending] = await Promise.all([read(targets), terminator])
    const given = text === null ? null : clipboardAnswer(targets, text, ending)
    const answer = given ?? (options.advertisesClipboard ? clipboardAnswer(targets, "", ending) : null)
    if (answer !== null && generationAsked === generation) void host.input(answer, false)
  }
  const readClipboard = host.clipboardRead
  const osc = attachOsc(xterm, {
    ...host,
    bell: () => live && host.bell(),
    notify: (notification) => live && host.notify(notification),
    clipboard: (text) => live && host.clipboard(text, "osc"),
    ...(readClipboard
      ? {
          clipboardQuery: (targets: string, terminator: Promise<OscTerminator>) => {
            if (live) answerClipboard(readClipboard, targets, terminator).catch((error: unknown) => console.debug("Caudra could not answer a clipboard query", error))
          },
        }
      : {}),
    prompt: (state) => predict({ kind: "prompt", state }),
  }, prompts)
  const switched = xterm.buffer.onBufferChange((buffer) => predict({ kind: "screen", alternate: buffer.type === ALTERNATE_BUFFER }))
  const resized = xterm.onResize(() => predict({ kind: "resize" }))
  const ticking = window.setInterval(() => {
    const rtt = host.rtt()
    if (rtt !== null) predict({ kind: "rtt", srtt: rtt })
    predict({ kind: "tick", now: performance.now() })
  }, PREDICT_TICK_MS)
  const selectedSpan = (): Span | null => {
    const range = xterm.getSelectionPosition()
    return range ? { start: range.start.y * xterm.cols + range.start.x, end: range.end.y * xterm.cols + range.end.x } : null
  }
  const selectSpan = ({ start, end }: Span) => xterm.select(start % xterm.cols, Math.floor(start / xterm.cols), end - start)
  const selectionWatchers = new Set<() => void>()
  /** The selection, with a marker that follows its first line as a resize trims the top of a full scrollback. */
  const keepSelection = (): KeptSelection | null => {
    const span = selectedSpan()
    const buffer = xterm.buffer.active
    if (span === null || buffer.type === ALTERNATE_BUFFER) return null
    return { span, cols: xterm.cols, first: xterm.registerMarker(Math.floor(span.start / xterm.cols) - buffer.baseY - buffer.cursorY) }
  }
  /** xterm clears the selection whenever the row count changes, though rows alone move no line on the normal screen,
   * so the same cells are selected again. New columns reflow the lines, so the selection then stays cleared. */
  const restoreSelection = ({ span, cols, first }: KeptSelection) => {
    if (cols === xterm.cols && !xterm.hasSelection() && !first.isDisposed) {
      xterm.select(span.start % cols, first.line, span.end - span.start)
      for (const watcher of selectionWatchers) watcher()
    }
    first.dispose()
  }
  let size = ""
  const refit = () => {
    if (element.clientWidth === 0 || element.clientHeight === 0) {
      return
    }
    const kept = options.touchSelects ? keepSelection() : null
    fit.fit()
    if (kept) restoreSelection(kept)
    const next = measuredSize(xterm)
    const key = JSON.stringify(next)
    if (key !== size) {
      size = key
      host.resize(next)
    }
  }
  const remeasured = renderService(xterm).onDimensionsChange(refit)
  const observer = new ResizeObserver(refit)
  observer.observe(element)
  refit()
  const setFontSize = (size: number) => {
    if (xterm.options.fontSize === size) return
    xterm.options.fontSize = size
    element.style.setProperty("--terminal-font-size", `${size}px`)
    refit()
  }
  const screenGeometry = (): ScreenGeometry | null => {
    const cell = renderService(xterm).dimensions?.css.cell
    const screen = xterm.element?.querySelector(SCREEN)
    if (!cell || !screen || cell.width <= 0 || cell.height <= 0) return null
    const { left, top } = screen.getBoundingClientRect()
    return { left, top, cellWidth: cell.width, cellHeight: cell.height, cols: xterm.cols, rows: xterm.rows }
  }
  // The cells a drag keeps selected wherever the finger goes: the word a long press chose, or the end a handle did not hold.
  let anchor: Span | null = null
  const dragSelection = (at: Point) => {
    const screen = screenGeometry()
    if (anchor === null || screen === null) return
    const { col, row } = cellAt(at, screen)
    selectSpan(spanning(anchor, (xterm.buffer.active.viewportY + row) * screen.cols + col))
  }
  const touchSelection: TouchSelection = {
    start: (at) => {
      const screen = screenGeometry()
      if (screen === null) return
      const cell = cellAt(at, screen)
      const row = xterm.buffer.active.viewportY + cell.row
      const line = xterm.buffer.active.getLine(row)
      if (line === undefined) return
      const word = wordAt(line, screen.cols, cell.col, xterm.options.wordSeparator ?? "")
      anchor = { start: row * screen.cols + word.start, end: row * screen.cols + word.end }
      selectSpan(anchor)
      for (const watcher of selectionWatchers) watcher()
      host.longPressed?.()
    },
    extend: dragSelection,
    clear: () => {
      anchor = null
      xterm.clearSelection()
    },
  }
  /** Has xterm's encoder tell the program of `button`'s `action` at the cell and pixel under `at`, as the mouse would. */
  const reportMouse = (button: number, action: number, at: Point) => {
    const screen = screenGeometry()
    if (screen === null) return
    const { col, row } = cellAt(at, screen)
    const pixel = (offset: number, extent: number) => Math.floor(Math.min(Math.max(offset, 0), extent - 1))
    const x = pixel(at.x - screen.left, screen.cols * screen.cellWidth)
    const y = pixel(at.y - screen.top, screen.rows * screen.cellHeight)
    coreMouseService(xterm).triggerMouseEvent({ col, row, x, y, button, action, ctrl: false, alt: false, shift: false })
  }
  // xterm's own wheel reports ignore `deltaX`, so the sideways turn goes to its encoder directly.
  const scrollSideways = (columns: number, at: Point) => {
    const turns = Math.abs(columns)
    if (reportsWheel(xterm.modes.mouseTrackingMode)) {
      const action = columns > 0 ? WHEEL_RIGHT : WHEEL_LEFT
      for (let turned = 0; turned < turns; turned++) reportMouse(WHEEL_BUTTON, action, at)
    } else if (xterm.buffer.active.type === ALTERNATE_BUFFER) {
      const modes = { applicationCursor: xterm.modes.applicationCursorKeysMode, control: false, alt: false }
      const arrow = extraKeyBytes(columns > 0 ? "ArrowRight" : "ArrowLeft", modes)
      for (let turned = 0; turned < turns; turned++) xterm.input(arrow, true)
    }
  }
  // The encoder sends only what the program's mouse mode asks for: X10 only the press, VT200 no drag.
  const touchButton: TouchButton = {
    taken: () => xterm.modes.mouseTrackingMode !== NO_MOUSE,
    report: (action, at) => {
      if (action === "press") {
        touchSelection.clear()
        host.longPressed?.()
      }
      reportMouse(LEFT_BUTTON, BUTTON_ACTIONS[action], at)
    },
  }
  const touches = attachTouch(element, {
    cellHeight: () => renderService(xterm).dimensions?.css.cell.height ?? 0,
    fontSize: () => xterm.options.fontSize ?? options.fontSize,
    scroll: (lines, at) => {
      if (scrollsBack(xterm.buffer.active.type, xterm.modes.mouseTrackingMode)) xterm.scrollLines(lines)
      else turnWheel(xterm.element, lines, at)
    },
    resize: setFontSize,
    resized: host.fontSizeSettled,
    ...(options.touchSelects ? { selection: touchSelection, button: touchButton } : {}),
    ...(options.touchScrollsSideways ? { scrollSideways } : {}),
  })
  xterm.textarea?.setAttribute(AUTOCOMPLETE, OFF)
  const stopTyping = options.keyboardAppKeys ? typeKeyboardAppKeys(element, xterm) : () => undefined
  const act = (mark: ScreenMark) => {
    if (mark.kind === "echoed") predict({ kind: "echoed", seq: mark.seq, grid })
    else if (mark.kind === "answering") answering = true
    else {
      live = true
      if (reportsChanges) report()
    }
  }
  /** Draws `bytes`, acting on each of `marks` once the bytes before it drew, then calls `done`.
   * Marks come in order, and those of a write before a reset do nothing. */
  const write = (bytes: Uint8Array, done: () => void, marks: readonly PlacedMark[] = []) => {
    const generationWritten = generation
    let from = 0
    for (const { at, mark } of marks) {
      xterm.write(bytes.subarray(from, at), () => generationWritten === generation && act(mark))
      from = Math.max(from, at)
    }
    xterm.write(bytes.subarray(from), done)
  }
  return {
    xterm,
    write,
    /** Acts on `mark` once everything written before it drew, then calls `done`. */
    mark: (mark: ScreenMark, done: () => void) => write(NOTHING, done, [{ at: 0, mark }]),
    /** Clears the screen and its scrollback once the writes before it drew, for a stream that
     * replays the terminal. Its clipboard writes, bells and notifications stay quiet until a
     * `live` mark. */
    reset: () => {
      const generationReset = ++generation
      live = false
      answering = false
      predictor = startPredictor(predictor.setting)
      overlay.draw([])
      releaseAll()
      xterm.write(NOTHING, () => {
        // A newer reset clears the screen itself, and a closed terminal has no renderer left to draw with.
        if (generationReset !== generation) return
        prompts.dispose()
        reportsChanges = false
        xterm.reset()
      })
    },
    setFontSize,
    setAppearance: (next: keyof typeof THEMES) => {
      if (next === appearance) return
      appearance = next
      xterm.options.theme = THEMES[next]
      xterm.options.minimumContrastRatio = MINIMUM_CONTRAST[next]
      if (live && reportsChanges) report()
    },
    setPrediction: (setting: PredictSetting) => predict({ kind: "setting", setting }),
    jumpPrompt: (direction: -1 | 1) => {
      const line = prompts.next(xterm.buffer.active.viewportY, direction)
      if (line !== null) xterm.scrollToLine(line)
    },
    /** Sends `key`, or holds a latch for the next key, or lets a held or locked one go. */
    press: (key: KeyRowKey) => {
      if (isLatch(key)) setLatch(key, held(key) ? OFF_LATCH : ONCE_LATCH)
      else {
        const modes = { applicationCursor: xterm.modes.applicationCursorKeysMode, control: held("Control"), alt: held("Alt") }
        xterm.input(extraKeyBytes(key, modes), true)
      }
    },
    /** Holds `latch` until it is pressed again, or lets it go if locked. */
    lock: (latch: Latch) => setLatch(latch, latches[latch] === LOCKED_LATCH ? OFF_LATCH : LOCKED_LATCH),
    /** Types `text` as the keyboard does, under the latches. */
    type: (text: string) => xterm.input(text, true),
    /** Holds the selection's `end` for a handle: `dragSelection` then moves it, keeping the cell at the other end. */
    grabSelection: (end: SelectionEnd) => {
      const span = selectedSpan()
      anchor = span && (end === "end" ? { start: span.start, end: span.start + 1 } : { start: span.end - 1, end: span.end })
    },
    dragSelection,
    /** Calls `listener` as the selection changes, and as a long press or a resize selects again even where xterm tells
     * of no change: it tells only of a span other than the last it told of, which clearing the selection never resets. */
    onSelectionChange: (listener: () => void): IDisposable => {
      const changed = xterm.onSelectionChange(listener)
      selectionWatchers.add(listener)
      return {
        dispose: () => {
          changed.dispose()
          selectionWatchers.delete(listener)
        },
      }
    },
    /** The first and last selected cells on the page, or null with nothing selected. */
    selectionCells: (): { first: CellBox; last: CellBox } | null => {
      const span = selectedSpan()
      const screen = screenGeometry()
      if (span === null || screen === null || span.end <= span.start) return null
      const { viewportY } = xterm.buffer.active
      return { first: cellBox(span.start, viewportY, screen), last: cellBox(span.end - 1, viewportY, screen) }
    },
    dispose: () => {
      generation++
      touches.dispose()
      stopTyping()
      observer.disconnect()
      window.clearInterval(ticking)
      files.dispose()
      keyed.dispose()
      copied.dispose()
      binary.dispose()
      switched.dispose()
      resized.dispose()
      remeasured.dispose()
      overlay.dispose()
      for (const handler of handlers) handler.dispose()
      osc.dispose()
      xterm.dispose()
    },
  }
}
