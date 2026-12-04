export const DIGITS = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"] as const
export type Digit = (typeof DIGITS)[number]

/** What a key asks of Present. */
export type Command =
  | "next-step"
  | "previous-step"
  | "next-slide"
  | "previous-slide"
  | "first"
  | "last"
  | "enter"
  | "backspace"
  | "escape"
  | "fullscreen"
  | "overview"
  | "go-to"
  | "black"
  | "white"
  | "help"
  | "presenter"
  | "draw"
  | "eraser"
  | "undo"
  | "redo"
  | "clear-ink"
  | Digit

export type KeyPress = Pick<KeyboardEvent, "key" | "shiftKey" | "ctrlKey" | "metaKey" | "altKey"> & Partial<Pick<KeyboardEvent, "code">>

const PLAIN: Readonly<Record<string, Command>> = {
  ArrowRight: "next-step",
  " ": "next-step",
  PageDown: "next-step",
  ArrowLeft: "previous-step",
  PageUp: "previous-step",
  ArrowDown: "next-slide",
  ArrowUp: "previous-slide",
  Home: "first",
  End: "last",
  Enter: "enter",
  Backspace: "backspace",
  Escape: "escape",
  f: "fullscreen",
  o: "overview",
  g: "go-to",
  b: "black",
  ".": "black",
  w: "white",
  p: "presenter",
  d: "draw",
  e: "eraser",
  z: "undo",
  c: "clear-ink",
}
/** Keys pressed with Shift. A layout may need Shift to type `?` or a digit, so those count either way. */
const SHIFTED: Readonly<Record<string, Command>> = {
  " ": "previous-step",
  ArrowRight: "next-slide",
  ArrowLeft: "previous-slide",
  Escape: "escape",
  Z: "redo",
}
/** Keys pressed with Ctrl or, on a Mac, Meta, which Present takes only in ink mode. */
const CONTROL: Readonly<Record<string, Command>> = { z: "undo", y: "redo" }
const CONTROL_SHIFTED: Readonly<Record<string, Command>> = { Z: "redo", z: "redo" }
const ANY_SHIFT: Readonly<Record<string, Command>> = { "?": "help", ...Object.fromEntries(DIGITS.map((digit) => [digit, digit])) }
/** Where a key types text. Sliders are left out, so a clicker's keys move the talk while one has focus. */
const TEXT_ENTRY = [
  "textarea",
  "select",
  "[contenteditable]:not([contenteditable='false'])",
  "input:not([type])",
  ...["text", "search", "number", "email", "url", "tel", "password"].map((type) => `input[type='${type}']`),
].join(", ")
const MULTILINE = "textarea, [contenteditable]"
const CLICKER_KEYS: ReadonlySet<string> = new Set(["PageUp", "PageDown"])
const CONTROL_ELEMENT = "button, [role='button'], a[href], summary"
const ACTIVATING_KEYS: ReadonlySet<string> = new Set([" ", "Enter"])
const LATIN_LETTER = /^[a-z]$/i
/** The `code` of a letter key, which names the key a US layout puts that letter on. */
const LETTER_CODE = /^Key([A-Z])$/
const ASCII_END = 0x7f
const OVERVIEW_MOVES: Partial<Record<Command, { across: number; down: number }>> = {
  "next-step": { across: 1, down: 0 },
  "previous-step": { across: -1, down: 0 },
  "next-slide": { across: 0, down: 1 },
  "previous-slide": { across: 0, down: -1 },
}

/** The command `press` gives, or null for a key Present leaves alone, as any with Alt, and any with
 * Ctrl or Meta but undo and redo while `inking`. */
export function commandOf(press: KeyPress, inking = false): Command | null {
  if (press.altKey) return null
  const key = keyOf(press)
  if (press.ctrlKey || press.metaKey) return inking ? ((press.shiftKey ? CONTROL_SHIFTED : CONTROL)[key] ?? null) : null
  return ANY_SHIFT[key] ?? (press.shiftKey ? SHIFTED : PLAIN)[key] ?? null
}

/** The key `press` names, a letter in the case Shift gives it whatever Caps Lock says, and on a
 * layout that types no Latin letters, the letter a US layout puts on the key. */
function keyOf({ key, code, shiftKey }: KeyPress): string {
  const letter = LATIN_LETTER.test(key) ? key : key.length === 1 && key.charCodeAt(0) > ASCII_END ? LETTER_CODE.exec(code ?? "")?.[1] : undefined
  if (letter === undefined) return key
  return shiftKey ? letter.toUpperCase() : letter.toLowerCase()
}

/** Whether `key` pressed in `target` edits the text there rather than moving the talk: any key in a
 * text field but Page Up and Page Down, which a clicker sends and a field of one line has no use for. */
export function typesText(target: Element | null, key: string): boolean {
  const field = target?.closest(TEXT_ENTRY)
  return field != null && (field.matches(MULTILINE) || !CLICKER_KEYS.has(key))
}

/** Whether `key` pressed on `target` activates the control there, as Space and Enter do on a button. */
export function activatesControl(target: Element | null, key: string): boolean {
  return ACTIVATING_KEYS.has(key) && target?.closest(CONTROL_ELEMENT) != null
}

/** Takes focus off a control a pointer clicked, `detail` clicks in a row, so Space and Enter go on
 * moving the talk rather than pressing it again. A click a key made, whose `detail` is 0, keeps it. */
export function releaseClicked(target: EventTarget | null, detail: number) {
  const control = detail > 0 && target instanceof Element ? target.closest(CONTROL_ELEMENT) : null
  if (control instanceof HTMLElement) control.blur()
}

export function isDigit(command: Command): command is Digit {
  return (DIGITS as readonly string[]).includes(command)
}

/** The slide number typed so far once `digit` follows `typed`, at most `longest` digits long. */
export function typedNumber(typed: string, digit: Digit, longest: number): string {
  return (typed + digit).replace(/^0+/, "").slice(0, longest)
}

/** Where the overview's selection goes from `index` on `command` in a grid of `columns` columns
 * holding `count` slides, or null for a command that moves no selection. A move past the grid's edge
 * stays. */
export function overviewMove(index: number, command: Command, columns: number, count: number): number | null {
  if (command === "first") return 0
  if (command === "last") return count - 1
  const move = OVERVIEW_MOVES[command]
  if (move === undefined) return null
  const to = index + move.across + move.down * columns
  return to >= 0 && to < count ? to : index
}
