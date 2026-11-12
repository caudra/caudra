import { gotoLine, openSearchPanel, search, searchKeymap, selectNextOccurrence, selectSelectionMatches } from "@codemirror/search"
import { EditorState, type Extension } from "@codemirror/state"
import { EditorView, keymap, type Command, type KeyBinding } from "@codemirror/view"

const MATCH_COLOR = "--graph-1"
const FIND_NEXT_KEY = "Mod-g"
const FIND_SCOPES = "editor search-panel"
const REPLACE_FIELD = ".cm-search [name=replace]"
const CONTROL_HEIGHT = "28px"
const TOUCH_TARGET = "44px"
/** The editor binds these elsewhere, to VS Code's keys: Mod-d adds the next occurrence and Mod-F2 selects every one. */
const BOUND_ELSEWHERE: readonly unknown[] = [selectNextOccurrence, selectSelectionMatches]
/** The panel's words in the app's sentence case, matching the diff's find bar. */
const PHRASES = {
  next: "Next", previous: "Previous", all: "Select all", "match case": "Match case", regexp: "Regular expression", "by word": "Whole word",
  replace: "Replace", "replace all": "Replace all", close: "Close", go: "Go",
}

/** Opens the find panel with the cursor in its Replace field, or in Find when the text is read-only. */
export const openReplacePanel: Command = view => {
  openSearchPanel(view)
  const field = view.dom.querySelector<HTMLInputElement>(REPLACE_FIELD)
  field?.focus()
  field?.select()
  return true
}

/** Whether Shift is down for the key the keymap is resolving. CodeMirror reads Mod+Shift+F as Mod-f
 * when Shift leaves the key lowercase, and the project search owns Mod+Shift+F. */
let shifted = false
const noteShift: KeyBinding = { any: (_, event) => { shifted = event.shiftKey; return false }, scope: FIND_SCOPES }
export const openUnshifted: Command = view => !shifted && openSearchPanel(view)

/** CodeMirror's find keys as VS Code binds them: Ctrl+G goes to a line everywhere, so Mod-g finds
 * the next match only on macOS, and Mod-h (Cmd+Alt+F on macOS) opens Replace. F3 steps on every platform. */
export const findKeymap: readonly KeyBinding[] = [
  noteShift,
  ...searchKeymap.filter(binding => !BOUND_ELSEWHERE.includes(binding.run)).map(binding =>
    binding.key === FIND_NEXT_KEY ? { ...binding, key: undefined, mac: binding.key } : binding.run === openSearchPanel ? { ...binding, run: openUnshifted } : binding),
  { key: "Ctrl-g", run: gotoLine },
  { key: "Mod-h", mac: "Mod-Alt-f", run: openReplacePanel },
]

const tint = (share: number) => `color-mix(in srgb, var(${MATCH_COLOR}) ${share}%, transparent)`
const BUTTONS = [".cm-button", ".cm-search [name=close]", ".cm-dialog-close"]
const CLOSE = BUTTONS.slice(1).join(", ")

const theme = EditorView.theme({
  ".cm-panels": { backgroundColor: "var(--muted)", color: "var(--foreground)", fontFamily: "var(--font-sans)" },
  ".cm-panels-top": { borderBottom: "1px solid var(--border)" },
  ".cm-panels-bottom": { borderTop: "1px solid var(--border)" },
  ".cm-panel.cm-search, .cm-panel.cm-dialog": { padding: "4px 40px 4px 8px" },
  ".cm-panel.cm-search label, .cm-panel.cm-dialog label": { color: "var(--muted-foreground)", verticalAlign: "middle" },
  ".cm-panel.cm-search label": { fontSize: "0.75rem" },
  ".cm-panel.cm-dialog label": { fontSize: "inherit" },
  ".cm-panel input[type=checkbox]": { accentColor: "var(--primary)", verticalAlign: "middle" },
  ".cm-textfield": {
    fontSize: "inherit", fontFamily: "var(--font-mono)", height: CONTROL_HEIGHT, padding: "0 8px", color: "var(--foreground)",
    backgroundColor: "var(--background)", border: "1px solid var(--input)", borderRadius: "6px",
  },
  ".cm-textfield:focus-visible": { outline: "2px solid var(--ring)", outlineOffset: "-1px" },
  ".cm-button": {
    fontSize: "0.75rem", height: CONTROL_HEIGHT, padding: "0 8px", color: "var(--foreground)", backgroundColor: "var(--background)",
    backgroundImage: "none", border: "1px solid var(--border)", borderRadius: "6px", touchAction: "manipulation",
  },
  ".cm-button:active": { backgroundImage: "none", backgroundColor: "var(--accent)" },
  [CLOSE]: { minWidth: CONTROL_HEIGHT, height: CONTROL_HEIGHT, fontSize: "1rem", color: "var(--muted-foreground)", borderRadius: "6px", cursor: "pointer", touchAction: "manipulation" },
  ".cm-searchMatch": { backgroundColor: tint(30) },
  ".cm-searchMatch-selected": { backgroundColor: tint(65), outline: `1px solid var(${MATCH_COLOR})` },
  "@media (pointer: coarse)": {
    [[".cm-textfield", ...BUTTONS].join(", ")]: { height: TOUCH_TARGET, minWidth: TOUCH_TARGET },
    ".cm-panel.cm-search label": { display: "inline-flex", alignItems: "center", minHeight: TOUCH_TARGET },
  },
  "@media (hover: hover)": { [BUTTONS.map(button => `${button}:hover`).join(", ")]: { color: "var(--foreground)", backgroundColor: "var(--accent)" } },
})

/** Find and replace in a panel above the text, and go to line in one below it. A read-only
 * editor's panel has no Replace field. */
export const find: Extension = [search({ top: true }), keymap.of(findKeymap), EditorState.phrases.of(PHRASES), theme]
