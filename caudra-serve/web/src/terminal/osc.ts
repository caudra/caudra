import type { IDisposable, IMarker, Terminal } from "@xterm/xterm"
import { fromBase64, toBase64 } from "@/lib/base64"
import type { Progress, ProgressState, PromptState } from "@/terminal/signals"

/** OSC numbers the page acts on beside xterm's own titles and links. */
export const OSC_CWD = 7
export const OSC_NOTIFY = 9
export const OSC_CLIPBOARD = 52
export const OSC_KITTY_NOTIFY = 99
export const OSC_POINTER = 22
export const OSC_PROMPT = 133
export const OSC_RXVT = 777
/** The final byte of RIS, `ESC c`, which also resets the pointer shape. */
const RESET_FINAL = "c"
/** `OSC 9 ; 4 ; state ; percent`, ConEmu's progress, which shares OSC 9. */
const PROGRESS_PREFIX = "4;"
const RXVT_NOTIFY = "notify"
const CLIPBOARD_QUERY = "?"
/** The selections `OSC 52` names: clipboard, primary, secondary, select, and cut buffers 0 to 7. */
const CLIPBOARD_TARGETS = /^[cpqs0-7]*$/
const OSC_START = "\x1b]"
export const OSC_BEL = "\x07"
export const OSC_ST = "\x1b\\"
const DCS_START = "\x1bP"
const CAPABILITY_FOUND = "1+r"
const CAPABILITY_MISSING = "0+r"
const CAPABILITY_SEPARATOR = ";"
/** A capability name as XTGETTCAP sends it: its bytes in hex. */
const HEX_NAME = /^(?:[0-9a-f]{2})+$/i
/** The terminfo capability that sets the clipboard, and its value as terminfo source writes it,
 * which Neovim decodes and checks for `OSC 52` before it copies through it. */
const CLIPBOARD_CAPABILITY = hex("Ms")
const CLIPBOARD_CAPABILITY_VALUE = hex("\\E]52;%p1%s;%p2%s\\007")
/** The final byte of ST, `ESC \`, which xterm parses as an escape of its own right after the OSC it ends. */
const ST_FINAL = "\\"
const FILE_SCHEME = "file:"
export const MAX_TITLE_CHARS = 120
export const MAX_NOTIFICATION_CHARS = 256
/** The most text a program copies to the page's clipboard at once. */
export const MAX_CLIPBOARD_BYTES = 1024 * 1024
const MAX_CLIPBOARD_BASE64 = Math.ceil(MAX_CLIPBOARD_BYTES / 3) * 4
const MAX_PERCENT = 100
/** Prompt marks a terminal keeps for jumping between prompts. */
export const MAX_PROMPT_MARKS = 512
const CONTROL_CHARACTERS = /[\u0000-\u001f\u007f-\u009f]/g
const KITTY_PAYLOAD_KEY = "p"
const KITTY_TEXT_PAYLOADS = new Set(["title", "body"])
const POINTER_SET = "="
const POINTER_STACK_OR_QUERY = /^[<>?]/
const POINTER_NAME_SEPARATOR = ","
/** The CSS custom property the page's stylesheet reads a set pointer shape from. */
const POINTER_PROPERTY = "--terminal-pointer"
/** The CSS cursor names `OSC 22` may set, as kitty lists them. */
const POINTER_SHAPES: ReadonlySet<string> = new Set([
  "alias", "cell", "copy", "crosshair", "default", "e-resize", "ew-resize", "grab", "grabbing", "help",
  "move", "n-resize", "ne-resize", "nesw-resize", "no-drop", "not-allowed", "ns-resize", "nw-resize",
  "nwse-resize", "pointer", "progress", "s-resize", "se-resize", "sw-resize", "text", "vertical-text",
  "w-resize", "wait", "zoom-in", "zoom-out",
])

export interface TerminalNotification {
  title: string | null
  body: string
}

/** How a program ended its OSC, which ends the answer to it too. */
export type OscTerminator = typeof OSC_BEL | typeof OSC_ST

/** What a terminal's programs tell the page beyond what xterm draws. */
export interface TerminalSignals {
  title: (title: string) => void
  bell: () => void
  notify: (notification: TerminalNotification) => void
  /** `null` clears it. */
  progress: (progress: Progress | null) => void
  clipboard: (text: string) => void
  /** A program asked to read `targets` with `OSC 52 ; targets ; ?`, which goes unanswered without it. */
  clipboardQuery?: (targets: string, terminator: Promise<OscTerminator>) => void
  cwd: (path: string) => void
  prompt: (state: PromptState | null) => void
}

/** Text a program set, without control characters, at most `max` characters. */
export function cleanText(text: string, max: number): string {
  return [...text.replace(CONTROL_CHARACTERS, "")].slice(0, max).join("").trim()
}

/** `OSC 9 ; 4 ; state ; percent`'s progress, `null` to clear it, or
 * `undefined` when `data` is no progress report. */
export function parseProgress(data: string): Progress | null | undefined {
  if (!data.startsWith(PROGRESS_PREFIX)) return undefined
  const [state, percent] = data.slice(PROGRESS_PREFIX.length).split(";")
  const code = Number(state)
  if (!Number.isInteger(code) || code < 0 || code > 4) return undefined
  if (code === 0) return null
  const value = percent === undefined || percent === "" ? NaN : Number(percent)
  const clamped = Number.isFinite(value) ? Math.min(MAX_PERCENT, Math.max(0, Math.round(value))) : null
  return { state: code as ProgressState, percent: code === 3 ? null : clamped }
}

/** The notification an `OSC 9`, `OSC 777 ; notify` or `OSC 99` asks for, or `null`. */
export function parseNotification(ident: number, data: string): TerminalNotification | null {
  switch (ident) {
    case OSC_NOTIFY:
      return parseProgress(data) === undefined ? notification(null, data) : null
    case OSC_RXVT: {
      const [kind, title = "", ...body] = data.split(";")
      return kind === RXVT_NOTIFY ? notification(title, body.join(";")) : null
    }
    case OSC_KITTY_NOTIFY: {
      const split = data.indexOf(";")
      if (split < 0) return null
      const metadata = new Map(
        data
          .slice(0, split)
          .split(":")
          .filter((pair) => pair.includes("="))
          .map((pair) => [pair.slice(0, pair.indexOf("=")), pair.slice(pair.indexOf("=") + 1)])
      )
      const payload = metadata.get(KITTY_PAYLOAD_KEY) ?? "title"
      if (!KITTY_TEXT_PAYLOADS.has(payload)) return null
      return notification(null, data.slice(split + 1))
    }
  }
  return null
}

function notification(title: string | null, body: string): TerminalNotification | null {
  const cleanTitle = title === null ? null : cleanText(title, MAX_NOTIFICATION_CHARS) || null
  const cleanBody = cleanText(body, MAX_NOTIFICATION_CHARS)
  return cleanBody === "" && cleanTitle === null ? null : { title: cleanTitle, body: cleanBody }
}

/** The text `OSC 52 ; targets ; base64` copies, or `null` for a query, a
 * clear, a payload past [`MAX_CLIPBOARD_BYTES`], or one that does not decode. */
export function parseClipboard(data: string): string | null {
  const split = data.indexOf(";")
  if (split < 0) return null
  const payload = data.slice(split + 1)
  if (payload === "" || payload === CLIPBOARD_QUERY || payload.length > MAX_CLIPBOARD_BASE64) return null
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(fromBase64(payload))
  } catch {
    return null
  }
}

/** The targets `OSC 52 ; targets ; ?` asks to read, or `null` when `data` is no such query. */
export function parseClipboardQuery(data: string): string | null {
  const split = data.indexOf(";")
  if (split < 0 || data.slice(split + 1) !== CLIPBOARD_QUERY) return null
  const targets = data.slice(0, split)
  return CLIPBOARD_TARGETS.test(targets) ? targets : null
}

/** The answer that hands `text` to a program's query of `targets`, or `null` past [`MAX_CLIPBOARD_BYTES`]. */
export function clipboardAnswer(targets: string, text: string, terminator: OscTerminator): string | null {
  const bytes = new TextEncoder().encode(text)
  if (bytes.length > MAX_CLIPBOARD_BYTES) return null
  return `${OSC_START}${OSC_CLIPBOARD};${targets};${toBase64(bytes)}${terminator}`
}

function hex(text: string): string {
  return [...new TextEncoder().encode(text)].map((byte) => byte.toString(16).toUpperCase().padStart(2, "0")).join("")
}

/** The answers to XTGETTCAP's `DCS + q name;… ST`, one DCS per hex name, as Neovim's `vim.termcap`
 * reads them: `DCS 1 + r name=value ST` for `Ms`, the one capability reported, and
 * `DCS 0 + r name ST` for any other, so a program waits for none. */
export function capabilityAnswers(data: string): string {
  return data
    .split(CAPABILITY_SEPARATOR)
    .filter((name) => HEX_NAME.test(name))
    .map((name) =>
      name.toUpperCase() === CLIPBOARD_CAPABILITY
        ? `${DCS_START}${CAPABILITY_FOUND}${name}=${CLIPBOARD_CAPABILITY_VALUE}${OSC_ST}`
        : `${DCS_START}${CAPABILITY_MISSING}${name}${OSC_ST}`
    )
    .join("")
}

/** The directory `OSC 7 ; file://host/path` reports, whatever the host. */
export function parseCwd(data: string): string | null {
  let url: URL
  try {
    url = new URL(data)
  } catch {
    return null
  }
  if (url.protocol !== FILE_SCHEME || url.pathname === "") return null
  try {
    return decodeURIComponent(url.pathname)
  } catch {
    return null
  }
}

/** What an `OSC 133` mark says of the shell, or `undefined` for a mark it
 * does not change: `A` and `B` start the prompt and its input, `C` a
 * command's output, and `D` ends the command. */
export function parsePromptMark(data: string): PromptState | null | undefined {
  switch (data.split(";")[0]) {
    case "A":
    case "B":
      return "input"
    case "C":
      return "command"
    case "D":
      return null
  }
  return undefined
}

/** The shape `OSC 22 ; [=] name[,name…]` sets, the first of its names in
 * [`POINTER_SHAPES`]; `null` when empty, to reset it; or `undefined` for a
 * push, a pop, a query, or no known name, which leave it as it is. */
export function parsePointer(data: string): string | null | undefined {
  if (POINTER_STACK_OR_QUERY.test(data)) return undefined
  const names = data.startsWith(POINTER_SET) ? data.slice(POINTER_SET.length) : data
  if (names === "") return null
  return names.split(POINTER_NAME_SEPARATOR).find((name) => POINTER_SHAPES.has(name))
}

/** Shows `shape` over `xterm`'s screen, or xterm's own pointer for `null`. */
function showPointer(xterm: Terminal, shape: string | null) {
  const element = xterm.element
  if (element === undefined) return
  if (shape === null) {
    delete element.dataset.pointer
    element.style.removeProperty(POINTER_PROPERTY)
  } else {
    element.dataset.pointer = shape
    element.style.setProperty(POINTER_PROPERTY, shape)
  }
}

/** The prompts a terminal marked, for jumping between them. */
export class PromptMarks {
  private readonly marks: IMarker[] = []

  add(marker: IMarker | undefined) {
    if (marker === undefined) return
    if (this.marks.at(-1)?.line === marker.line) {
      marker.dispose()
      return
    }
    this.marks.push(marker)
    if (this.marks.length > MAX_PROMPT_MARKS) this.marks.shift()?.dispose()
  }

  /** The line of the prompt before (`-1`) or after (`1`) `line`, or `null`. */
  next(line: number, direction: -1 | 1): number | null {
    const lines = this.marks.filter((marker) => !marker.isDisposed).map((marker) => marker.line)
    const found = direction < 0 ? lines.findLast((at) => at < line) : lines.find((at) => at > line)
    return found ?? null
  }

  dispose() {
    for (const marker of this.marks) marker.dispose()
    this.marks.length = 0
  }
}

/** Hands what `xterm`'s programs say through OSC and BEL to `signals`, and
 * keeps its prompt marks. OSC 8 links stay with xterm's link handler. */
export function attachOsc(xterm: Terminal, signals: TerminalSignals, marks: PromptMarks): IDisposable {
  // Set from a query's end until the parse that holds it is over, by when its ST would have arrived.
  let awaitingTerminator: ((terminator: OscTerminator) => void) | null = null
  const terminatorOfQuery = () =>
    new Promise<OscTerminator>((resolve) => {
      awaitingTerminator = resolve
      queueMicrotask(() => {
        if (awaitingTerminator === resolve) awaitingTerminator = null
        resolve(OSC_BEL)
      })
    })
  const handlers = [
    xterm.onTitleChange((title) => signals.title(cleanText(title, MAX_TITLE_CHARS))),
    xterm.onBell(() => signals.bell()),
    xterm.parser.registerOscHandler(OSC_NOTIFY, (data) => {
      const progress = parseProgress(data)
      if (progress !== undefined) {
        signals.progress(progress)
        return true
      }
      const notification = parseNotification(OSC_NOTIFY, data)
      if (notification !== null) signals.notify(notification)
      return true
    }),
    xterm.parser.registerOscHandler(OSC_RXVT, (data) => {
      const notification = parseNotification(OSC_RXVT, data)
      if (notification === null) return false
      signals.notify(notification)
      return true
    }),
    xterm.parser.registerOscHandler(OSC_KITTY_NOTIFY, (data) => {
      const notification = parseNotification(OSC_KITTY_NOTIFY, data)
      if (notification !== null) signals.notify(notification)
      return true
    }),
    xterm.parser.registerOscHandler(OSC_CLIPBOARD, (data) => {
      const targets = parseClipboardQuery(data)
      if (targets !== null) {
        signals.clipboardQuery?.(targets, terminatorOfQuery())
        return true
      }
      const text = parseClipboard(data)
      if (text !== null) signals.clipboard(text)
      return true
    }),
    xterm.parser.registerOscHandler(OSC_CWD, (data) => {
      const path = parseCwd(data)
      if (path !== null) signals.cwd(path)
      return true
    }),
    xterm.parser.registerOscHandler(OSC_PROMPT, (data) => {
      const state = parsePromptMark(data)
      if (state === undefined) return true
      if (data.startsWith("A")) marks.add(xterm.registerMarker(0))
      signals.prompt(state)
      return true
    }),
    xterm.parser.registerOscHandler(OSC_POINTER, (data) => {
      const shape = parsePointer(data)
      if (shape !== undefined) showPointer(xterm, shape)
      return true
    }),
    xterm.parser.registerEscHandler({ final: ST_FINAL }, () => {
      awaitingTerminator?.(OSC_ST)
      awaitingTerminator = null
      return false
    }),
    xterm.parser.registerEscHandler({ final: RESET_FINAL }, () => {
      showPointer(xterm, null)
      return false
    }),
  ]
  return {
    dispose: () => {
      for (const handler of handlers) handler.dispose()
      showPointer(xterm, null)
      marks.dispose()
    },
  }
}
