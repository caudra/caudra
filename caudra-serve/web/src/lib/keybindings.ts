const LETTER = /^[a-z]$/
const LETTER_CODE = /^Key([A-Z])$/

export interface KeyContext {
  typing: boolean
  /** Typing in a code editor, which takes the editor keys a text field leaves alone. */
  editor: boolean
  terminal: boolean
  dialog: boolean
  online: boolean
}

export interface Keybinding {
  id: string
  keys: string
  label: string
  when: (context: KeyContext) => boolean
  run?: () => void
}

/** Keys that open the New picker. Most browsers keep Ctrl+N and Cmd+N for a
 * new window, so `alt+n` works in a browser tab too, and `mod+n` only where
 * Caudra runs as an installed app. */
export const NEW_TAB_KEYS = {
  ctrl: "ctrl+n",
  alt: "alt+n",
  app: "mod+n",
} as const
export const SHELL_KEYS = {
  sidebar: "mod+b",
  panel: "mod+shift+b",
  help: "?",
  palette: "mod+k",
  docs: "mod+/",
  nextSession: "mod+alt+arrowdown",
  previousSession: "mod+alt+arrowup",
  nextNeeding: "mod+shift+arrowdown",
  undo: "mod+z",
} as const
export const TAB_KEYS = {
  close: "alt+w",
  closeAll: "alt+shift+w",
  pin: "alt+shift+p",
  copyPath: "alt+shift+c",
  copyRelativePath: "mod+alt+shift+c",
} as const
/** VS Code's keys for the code editors, which also work outside them. */
export const EDITOR_KEYS = {
  wordWrap: "alt+z",
} as const
/** Ctrl+T opens a browser tab before the page sees it, so the todo list takes Alt+T. */
export const CHAT_KEYS = {
  todos: "alt+t",
} as const
export const RESERVED_KEYS = [
  { id: "quick-open", keys: "mod+p", label: "Quick open" },
  { id: "find", keys: "mod+f", label: "Find in conversation" },
] as const

/** Where an Alt+letter key works: anywhere but a terminal or a dialog. On a
 * Mac, Option+letter types a character such as ñ, so only outside text fields. */
export function altLetterContext(context: KeyContext, mac: boolean) {
  return !context.terminal && !context.dialog && (!mac || !context.typing)
}

/** Whether the page runs as an installed app, which gets Ctrl+N and Cmd+N. */
export function standalone(): boolean {
  return typeof matchMedia === "function" && matchMedia("(display-mode: standalone)").matches
}

export function shellContext(context: KeyContext) {
  return !context.typing && !context.terminal && !context.dialog
}

/** Where an editor key works: in a code editor, or anywhere a text field does not take it. */
export function editorContext(context: KeyContext) {
  return (!context.typing || context.editor) && !context.terminal && !context.dialog
}

export function keyContext(target: EventTarget | null, online: boolean): KeyContext {
  const element = target instanceof Element ? target : null
  return {
    typing: !!element?.closest(
      'input, textarea, select, .cm-editor, .monaco-editor, [contenteditable]:not([contenteditable="false"])'
    ),
    editor: !!element?.closest(".cm-editor"),
    terminal: !!element?.closest('[data-testid="terminal-screen"], .xterm'),
    dialog: document.querySelector('[role="dialog"], [role="alertdialog"]') !== null,
    online,
  }
}

export function matchesKey(event: KeyboardEvent, shortcut: string, mac: boolean): boolean {
  const parts = shortcut.toLowerCase().split("+")
  const key = parts.pop()!
  const ctrl = parts.includes("ctrl") || (parts.includes("mod") && !mac)
  const meta = parts.includes("meta") || (parts.includes("mod") && mac)
  return (
    pressedKey(event) === key &&
    event.ctrlKey === ctrl &&
    event.metaKey === meta &&
    event.altKey === parts.includes("alt") &&
    (key === "?" || event.shiftKey === parts.includes("shift"))
  )
}

function pressedKey(event: KeyboardEvent) {
  const key = event.key.toLowerCase()
  if (LETTER.test(key)) return key
  const physical = LETTER_CODE.exec(event.code)
  return physical ? physical[1].toLowerCase() : key
}

export function dispatchKey(
  event: KeyboardEvent,
  bindings: readonly Keybinding[],
  context: KeyContext,
  mac: boolean
) {
  if (event.defaultPrevented || event.isComposing || event.repeat) return
  const binding = bindings.find(
    (binding) => binding.run && matchesKey(event, binding.keys, mac) && binding.when(context)
  )
  if (binding?.run) {
    event.preventDefault()
    binding.run()
  }
}
