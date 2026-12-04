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
  | Digit

export type KeyPress = Pick<KeyboardEvent, "key" | "shiftKey" | "ctrlKey" | "metaKey" | "altKey">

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
}
/** Keys pressed with Shift. A layout may need Shift to type `?` or a digit, so those count either way. */
const SHIFTED: Readonly<Record<string, Command>> = {
  " ": "previous-step",
  ArrowRight: "next-slide",
  ArrowLeft: "previous-slide",
  Escape: "escape",
}
const ANY_SHIFT: Readonly<Record<string, Command>> = { "?": "help", ...Object.fromEntries(DIGITS.map((digit) => [digit, digit])) }
const OVERVIEW_MOVES: Partial<Record<Command, { across: number; down: number }>> = {
  "next-step": { across: 1, down: 0 },
  "previous-step": { across: -1, down: 0 },
  "next-slide": { across: 0, down: 1 },
  "previous-slide": { across: 0, down: -1 },
}

/** The command `press` gives, or null for a key Present leaves alone, as any with Ctrl, Alt, or Meta. */
export function commandOf(press: KeyPress): Command | null {
  if (press.ctrlKey || press.metaKey || press.altKey) return null
  return ANY_SHIFT[press.key] ?? (press.shiftKey ? SHIFTED : PLAIN)[press.key] ?? null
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
