const ESC = "\x1b"
/** xterm's modifier parameter, as in `CSI 1 ; 5 A`: one, plus 2 for Alt and 4 for Ctrl. */
const NO_MODIFIERS = 1
const ALT_PARAMETER = 2
const CONTROL_PARAMETER = 4
const CURSOR_FINALS = { ArrowUp: "A", ArrowDown: "B", ArrowRight: "C", ArrowLeft: "D", Home: "H", End: "F" } as const
const PAGE_NUMBERS = { PageUp: 5, PageDown: 6 } as const
const LOWERCASE_A = 0x61
const LOWERCASE_Z = 0x7a
const CASE_BIT = 0x20
const CONTROL_FIRST = 0x40
const CONTROL_LAST = 0x5f
const CONTROL_MASK = 0x1f
/** Termux's Fn layer: the keys a letter stands for while Fn is held. */
const FN_KEYS: Record<string, ExtraKey> = {
  w: "ArrowUp", a: "ArrowLeft", s: "ArrowDown", d: "ArrowRight",
  p: "PageUp", n: "PageDown", t: "Tab", e: "Escape",
}
/** The rest of Termux's Fn layer: Insert, symbols, Alt+b, Alt+f and Alt+x for readline and Emacs, Ctrl+\, and F1 to
 * F10 on the digits. */
const FN_TEXT: Record<string, string> = {
  i: `${ESC}[2~`, h: "~", u: "_", l: "|", ".": "\x1c",
  b: `${ESC}b`, f: `${ESC}f`, x: `${ESC}x`,
  "1": `${ESC}OP`, "2": `${ESC}OQ`, "3": `${ESC}OR`, "4": `${ESC}OS`, "5": `${ESC}[15~`,
  "6": `${ESC}[17~`, "7": `${ESC}[18~`, "8": `${ESC}[19~`, "9": `${ESC}[20~`, "0": `${ESC}[21~`,
}

const BACK_TAB = `${ESC}[Z`

export type ExtraKey = "Escape" | "Tab" | keyof typeof CURSOR_FINALS | keyof typeof PAGE_NUMBERS
/** A key the row holds down until the next key. Only the app's volume up holds Fn. */
export type Latch = "Control" | "Alt" | "Fn"
export type KeyRowKey = ExtraKey | Latch

export const LATCHES: readonly Latch[] = ["Control", "Alt", "Fn"]

export function isLatch(key: unknown): key is Latch {
  return (LATCHES as readonly unknown[]).includes(key)
}

const KEY_FACES: Record<KeyRowKey, { label: string; name: string }> = {
  Escape: { label: "Esc", name: "Escape" },
  Control: { label: "Ctrl", name: "Control" },
  Alt: { label: "Alt", name: "Alt" },
  Fn: { label: "Fn", name: "Function" },
  Tab: { label: "Tab", name: "Tab" },
  ArrowLeft: { label: "←", name: "Left arrow" },
  ArrowUp: { label: "↑", name: "Up arrow" },
  ArrowDown: { label: "↓", name: "Down arrow" },
  ArrowRight: { label: "→", name: "Right arrow" },
  Home: { label: "Home", name: "Home" },
  End: { label: "End", name: "End" },
  PageUp: { label: "PgUp", name: "Page up" },
  PageDown: { label: "PgDn", name: "Page down" },
}

export const SHOW_KEYBOARD = "Show keyboard"
export const HIDE_KEYBOARD = "Hide keyboard"

/** The keys a touch keyboard lacks. */
export const KEY_ROW: { key: ExtraKey | "Control"; label: string; name: string }[] = (
  ["Escape", "Control", "Tab", "ArrowLeft", "ArrowUp", "ArrowDown", "ArrowRight"] as const
).map((key) => ({ key, ...KEY_FACES[key] }))

/** What a key of the app's rows does: press a key, type text as the keyboard does, under the latches, or scroll to
 * the previous or next prompt. */
export type KeyPress = { key: KeyRowKey } | { text: string } | { prompt: -1 | 1 }
export interface KeyFace { press: KeyPress; label: string; name: string }
/** A key of the app's rows, with what a swipe up from it does instead and whether holding it repeats it. */
export interface AppKey extends KeyFace { popup?: KeyFace; repeats?: boolean }

function appKey(key: KeyRowKey, extra: Omit<AppKey, keyof KeyFace> = {}): AppKey {
  return { press: { key }, ...KEY_FACES[key], ...extra }
}

function typing(text: string, name: string): KeyFace {
  return { press: { text }, label: text, name }
}

/** Shows beside Alt while volume up holds Fn. */
export const APP_FN_KEY = appKey("Fn")

/** The app's rows, after Termux's: what a coding shell needs that a touch keyboard hides, with more on a swipe up. */
export const APP_KEY_ROWS: AppKey[][] = [
  [
    appKey("Escape", { popup: typing("~", "Tilde") }),
    { ...typing("/", "Slash"), popup: typing("\\", "Backslash") },
    { ...typing("-", "Minus"), popup: typing("|", "Pipe") },
    appKey("Home"),
    appKey("ArrowUp", { repeats: true }),
    appKey("End"),
    appKey("PageUp", { repeats: true, popup: { press: { prompt: -1 }, label: "$↑", name: "Previous prompt" } }),
  ],
  [
    appKey("Tab", { popup: { ...typing(BACK_TAB, "Shift Tab"), label: "⇤" } }),
    appKey("Control"),
    appKey("Alt"),
    appKey("ArrowLeft", { repeats: true }),
    appKey("ArrowDown", { repeats: true }),
    appKey("ArrowRight", { repeats: true }),
    appKey("PageDown", { repeats: true, popup: { press: { prompt: 1 }, label: "$↓", name: "Next prompt" } }),
  ],
]

/** What a terminal's keyboard sends for `key`. Arrows, Home and End follow
 * DECCKM, and those and the page keys carry xterm's modifier parameter while
 * Ctrl or Alt is held. Escape and Tab leave the latches to the typed text. */
export function extraKeyBytes(
  key: ExtraKey,
  { applicationCursor, control, alt }: { applicationCursor: boolean; control: boolean; alt: boolean }
): string {
  if (key === "Escape") return ESC
  if (key === "Tab") return "\t"
  const modifiers = NO_MODIFIERS + (alt ? ALT_PARAMETER : 0) + (control ? CONTROL_PARAMETER : 0)
  if (key === "PageUp" || key === "PageDown") {
    const number = PAGE_NUMBERS[key]
    return modifiers === NO_MODIFIERS ? `${ESC}[${number}~` : `${ESC}[${number};${modifiers}~`
  }
  const final = CURSOR_FINALS[key]
  if (modifiers !== NO_MODIFIERS) return `${ESC}[1;${modifiers}${final}`
  return `${ESC}${applicationCursor ? "O" : "["}${final}`
}

/** `typed` as Ctrl held with it would send it: one ASCII letter or one of
 * `@[\]^_` becomes its C0 control, space NUL and `?` DEL. Anything else,
 * a paste included, passes unchanged. */
export function withControl(typed: string): string {
  if (typed.length !== 1) return typed
  if (typed === " ") return "\x00"
  if (typed === "?") return "\x7f"
  const code = typed.charCodeAt(0)
  const upper = code >= LOWERCASE_A && code <= LOWERCASE_Z ? code - CASE_BIT : code
  return upper >= CONTROL_FIRST && upper <= CONTROL_LAST
    ? String.fromCharCode(upper & CONTROL_MASK)
    : typed
}

/** `typed` as Alt held with it would send it: one character after ESC, as
 * xterm's meta key sends. Anything longer, a paste or a key's sequence,
 * passes unchanged. */
export function withAlt(typed: string): string {
  return [...typed].length === 1 ? ESC + typed : typed
}

/** `typed` as Fn held with it sends it, after Termux's map, in either case: WASD the arrows, P and N the page keys,
 * T Tab, E Escape, and the digits F1 to F10. Any other character, a paste or a key's sequence passes unchanged. */
export function withFn(typed: string, { applicationCursor }: { applicationCursor: boolean }): string {
  if (typed.length !== 1) return typed
  const lower = typed.toLowerCase()
  const key = FN_KEYS[lower]
  if (key !== undefined) return extraKeyBytes(key, { applicationCursor, control: false, alt: false })
  return FN_TEXT[lower] ?? typed
}
