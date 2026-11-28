export const COPY = "Copy"
export const PASTE = "Paste"
export const SELECT_ALL = "Select all"
const PASTE_KEY = "v"
const PASTE_CODE = "KeyV"
const KEYDOWN = "keydown"
const TOUCH = "touch"
export const TOUCH_PASTE_HINT = "Long press here and choose Paste"
export const PASTE_FIELD = "Text to paste into the terminal"
export const CANCEL_PASTE = "Cancel paste"

/** Whether this browser runs on Apple's systems, where Cmd rather than Ctrl
 * pastes and Option rather than Shift forces a selection. */
export function onMac(): boolean {
  return /Mac|iPhone|iPad/.test(navigator.platform)
}

/** The key that pastes into a terminal, as the menu shows it. */
export function pasteKeys(mac: boolean): string {
  return mac ? "⌘V" : "Ctrl+V"
}

/** What the paste field asks for. Over plain HTTP the page may not read the
 * clipboard, but the browser still pastes into a field. */
export function pasteHint(mac: boolean, touch: boolean): string {
  return touch ? TOUCH_PASTE_HINT : `Press ${pasteKeys(mac)} to paste`
}

export function pasteRefused(mac: boolean): string {
  return `The browser refused to paste. Press ${pasteKeys(mac)} instead.`
}

/** Whether `event` is Ctrl+V or Ctrl+Shift+V outside a Mac, which the
 * browser should paste with rather than the terminal send as `^V`. A layout
 * without a Latin `v` still pastes on the key where `v` would be. */
export function pastesOnKey(event: Pick<KeyboardEvent, "type" | "key" | "code" | "ctrlKey" | "altKey" | "metaKey">, mac: boolean): boolean {
  return (
    !mac &&
    event.type === KEYDOWN &&
    event.ctrlKey &&
    !event.altKey &&
    !event.metaKey &&
    (event.key.toLowerCase() === PASTE_KEY || event.code === PASTE_CODE)
  )
}

/** What a right-click on the terminal needs to decide whether its menu opens. */
export interface MenuPress {
  /** Whether the program in the terminal asked for mouse reports. */
  mouseTracking: boolean
  shiftKey: boolean
  altKey: boolean
  pointerType: string
}

/** Whether a right-click opens the terminal's menu. A program that asked for
 * mouse reports gets a mouse's right-click, unless Shift, or Option on a Mac,
 * is held, the same key that selects there. A touch and hold always opens it. */
export function opensMenu(press: MenuPress, mac: boolean): boolean {
  return !press.mouseTracking || press.pointerType === TOUCH || (mac ? press.altKey : press.shiftKey)
}
