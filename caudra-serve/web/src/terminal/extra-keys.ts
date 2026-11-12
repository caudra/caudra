const ESC = "\x1b"
/** The modifier parameter xterm sends for Ctrl in `CSI 1 ; 5 A`. */
const CONTROL_PARAMETER = 5
const ARROW_FINALS = { ArrowUp: "A", ArrowDown: "B", ArrowRight: "C", ArrowLeft: "D" } as const
const LOWERCASE_A = 0x61
const LOWERCASE_Z = 0x7a
const CASE_BIT = 0x20
const CONTROL_FIRST = 0x40
const CONTROL_LAST = 0x5f
const CONTROL_MASK = 0x1f

export type Arrow = keyof typeof ARROW_FINALS
export type ExtraKey = "Escape" | "Tab" | Arrow

export const SHOW_KEYBOARD = "Show keyboard"
export const HIDE_KEYBOARD = "Hide keyboard"

/** The keys a touch keyboard lacks. */
export const KEY_ROW: { key: ExtraKey | "Control"; label: string; name: string }[] = [
  { key: "Escape", label: "Esc", name: "Escape" },
  { key: "Control", label: "Ctrl", name: "Control" },
  { key: "Tab", label: "Tab", name: "Tab" },
  { key: "ArrowLeft", label: "←", name: "Left arrow" },
  { key: "ArrowUp", label: "↑", name: "Up arrow" },
  { key: "ArrowDown", label: "↓", name: "Down arrow" },
  { key: "ArrowRight", label: "→", name: "Right arrow" }
]

/** What a terminal's keyboard sends for `key`. Arrows follow DECCKM and
 * carry xterm's Ctrl parameter while Ctrl is held. */
export function extraKeyBytes(
  key: ExtraKey,
  { applicationCursor, control }: { applicationCursor: boolean; control: boolean }
): string {
  if (key === "Escape") return ESC
  if (key === "Tab") return "\t"
  const final = ARROW_FINALS[key]
  if (control) return `${ESC}[1;${CONTROL_PARAMETER}${final}`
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
