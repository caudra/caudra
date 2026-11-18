import { matchesKey } from "#web/lib/keybindings"
import type { MarkColor } from "@/annotate/marks"

export const MAC = /Mac|iPhone|iPad/.test(globalThis.navigator?.platform ?? "")
/** Keys named by where they sit, so digits and `<` `>` work on any layout, as in Excalidraw. */
const PHYSICAL_KEYS: Record<string, string> = {
  ...Object.fromEntries(Array.from({ length: 10 }, (_, digit) => [`Digit${digit}`, String(digit)])),
  Comma: "<",
  Period: ">",
  Equal: "=",
  NumpadAdd: "=",
  Minus: "-",
  NumpadSubtract: "-"
}
const KEY_NAMES: Record<string, string> = {
  ctrl: "Ctrl",
  shift: "Shift",
  alt: "Alt",
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
  delete: "Delete",
  backspace: "Backspace",
  enter: "Enter",
  space: "Space",
  drag: "drag",
  wheel: "wheel",
  dblclick: "Double-click"
}
const ARIA_NAMES: Record<string, string> = {
  shift: "Shift",
  alt: "Alt",
  ctrl: "Control",
  arrowup: "ArrowUp",
  arrowdown: "ArrowDown",
  arrowleft: "ArrowLeft",
  arrowright: "ArrowRight",
  delete: "Delete",
  backspace: "Backspace"
}
/** While picking a color, these keys choose one, as in Excalidraw's color picker. */
export const COLOR_KEYS: Record<MarkColor, string> = { red: "q", yellow: "w", green: "e", blue: "r" }

export type KeyGroup = "Tools" | "Style" | "Edit" | "View"
export type EditorKey = {
  id: string
  label: string
  group: KeyGroup
  keys: readonly string[]
  /** The keys on a Mac, where they differ. */
  mac?: readonly string[]
}

/** Every editor shortcut. It drives the key handler, the button hints and the help list. */
export const EDITOR_KEYS = [
  { id: "tool-select", label: "Select", group: "Tools", keys: ["v", "1"] },
  { id: "tool-rect", label: "Rectangle", group: "Tools", keys: ["r", "2"] },
  { id: "tool-arrow", label: "Arrow", group: "Tools", keys: ["a", "5"] },
  { id: "tool-pen", label: "Pen", group: "Tools", keys: ["p", "7"] },
  { id: "tool-text", label: "Label", group: "Tools", keys: ["t", "8"] },
  { id: "tool-marker", label: "Numbered marker", group: "Tools", keys: ["m"] },
  { id: "tool-eraser", label: "Eraser", group: "Tools", keys: ["e", "0"] },
  { id: "constrain", label: "Square box, 15° arrow, straight move", group: "Tools", keys: ["shift+drag"] },
  { id: "pick-color", label: "Color: press S, then Q, W, E or R", group: "Style", keys: ["s"] },
  { id: "fill", label: "Highlight fill", group: "Style", keys: ["g"] },
  { id: "size-down", label: "Smaller", group: "Style", keys: ["mod+shift+<"] },
  { id: "size-up", label: "Larger", group: "Style", keys: ["mod+shift+>"] },
  { id: "undo", label: "Undo", group: "Edit", keys: ["mod+z"] },
  { id: "redo", label: "Redo", group: "Edit", keys: ["mod+shift+z", "ctrl+y"], mac: ["mod+shift+z"] },
  { id: "select-all", label: "Select all", group: "Edit", keys: ["mod+a"] },
  { id: "duplicate", label: "Duplicate", group: "Edit", keys: ["mod+d"] },
  { id: "edit-label", label: "Edit label", group: "Edit", keys: ["enter", "dblclick"] },
  { id: "delete", label: "Delete mark", group: "Edit", keys: ["delete", "backspace"] },
  { id: "clear", label: "Clear marks", group: "Edit", keys: ["mod+delete", "mod+backspace"] },
  { id: "nudge", label: "Nudge", group: "Edit", keys: ["arrowup", "arrowdown", "arrowleft", "arrowright"] },
  {
    id: "nudge-far",
    label: "Nudge further",
    group: "Edit",
    keys: ["shift+arrowup", "shift+arrowdown", "shift+arrowleft", "shift+arrowright"]
  },
  { id: "zoom-in", label: "Zoom in", group: "View", keys: ["mod+=", "mod+shift+="] },
  { id: "zoom-out", label: "Zoom out", group: "View", keys: ["mod+-"] },
  { id: "zoom-actual", label: "Zoom to 100%", group: "View", keys: ["mod+0"] },
  { id: "zoom-fit", label: "Zoom to fit", group: "View", keys: ["shift+1"] },
  { id: "zoom-selection", label: "Zoom to selection", group: "View", keys: ["shift+2"] },
  { id: "zoom-pointer", label: "Zoom at the pointer", group: "View", keys: ["mod+wheel"] },
  { id: "pan", label: "Pan", group: "View", keys: ["wheel", "space+drag"] },
  { id: "help", label: "Keyboard shortcuts", group: "View", keys: ["?"] }
] as const satisfies readonly EditorKey[]

export type EditorAction = (typeof EDITOR_KEYS)[number]["id"]
export const KEY_GROUPS: KeyGroup[] = ["Tools", "Style", "Edit", "View"]

export function keysOf(entry: EditorKey, mac: boolean): readonly string[] {
  return (mac && entry.mac) || entry.keys
}

export function editorKey(action: EditorAction): EditorKey {
  return EDITOR_KEYS.find((entry) => entry.id === action)!
}

/** `event` as the key at its physical place, keeping the modifiers held. */
function physical(event: KeyboardEvent): KeyboardEvent {
  const key = PHYSICAL_KEYS[event.code]
  if (!key) return event
  const { code, ctrlKey, metaKey, altKey, shiftKey } = event
  return new KeyboardEvent(event.type, { key, code, ctrlKey, metaKey, altKey, shiftKey })
}

export function editorAction(event: KeyboardEvent, mac: boolean): EditorAction | null {
  const pressed = physical(event)
  const entry = EDITOR_KEYS.find((entry) => keysOf(entry, mac).some((keys) => matchesKey(pressed, keys, mac)))
  return entry?.id ?? null
}

export function pickedColor(event: KeyboardEvent, mac: boolean): MarkColor | null {
  const colors = Object.keys(COLOR_KEYS) as MarkColor[]
  return colors.find((color) => matchesKey(event, COLOR_KEYS[color], mac)) ?? null
}

/** How the help list and button titles show `keys`, with Mod as ⌘ on a Mac and Ctrl elsewhere. */
export function keyLabel(keys: string, mac: boolean): string {
  return keys
    .split("+")
    .map((part) => (part === "mod" ? (mac ? "⌘" : "Ctrl") : (KEY_NAMES[part] ?? part.toUpperCase())))
    .join("+")
}

/** The keys that run `action`, as text. */
export function shortcutText(action: EditorAction, mac: boolean): string {
  return keysOf(editorKey(action), mac)
    .map((keys) => keyLabel(keys, mac))
    .join(" or ")
}

/** A control's title, naming the keys that work it. */
export function keyTitle(action: EditorAction, mac: boolean): string {
  return `${editorKey(action).label} (${shortcutText(action, mac)})`
}

/** A control's `aria-keyshortcuts`. */
export function ariaKeys(action: EditorAction, mac: boolean): string {
  return keysOf(editorKey(action), mac)
    .map((keys) =>
      keys
        .split("+")
        .map((part) => (part === "mod" ? (mac ? "Meta" : "Control") : (ARIA_NAMES[part] ?? part.toUpperCase())))
        .join("+")
    )
    .join(" ")
}
