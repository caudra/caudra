import { autocompletion, closeBrackets, closeBracketsKeymap, completeAnyWord, type CompletionSource } from "@codemirror/autocomplete"
import { history, historyKeymap, indentWithTab } from "@codemirror/commands"
import { bracketMatching, indentOnInput } from "@codemirror/language"
import { Compartment, EditorState, type Extension } from "@codemirror/state"
import { EditorView, highlightSpecialChars, highlightTrailingWhitespace, keymap, type KeyBinding } from "@codemirror/view"

import { indentation } from "./indentation"
import { editorKeymap, multiCursor } from "./multi-cursor"

/** Bidirectional embeddings and the first-strong isolate, which CodeMirror's defaults leave out.
 * The zero-width joiners stay unmarked, because emoji and several scripts need them. */
const HIDDEN_CHARACTERS = /[\u202a-\u202c\u2068]/
/** Markdown ends a line with two spaces to break it. */
const MARKDOWN = /\.(md|mdx|markdown)$/i

type ReadingOptions = { path: string }
type EditingOptions = ReadingOptions & { save?: () => void }

const readingTheme = EditorView.theme({
  ".cm-trailingSpace": { backgroundColor: "color-mix(in srgb, var(--destructive) 10%, transparent)", borderBottom: "1px dashed color-mix(in srgb, var(--destructive) 50%, transparent)" },
})

const completionTheme = EditorView.theme({
  ".cm-tooltip": { backgroundColor: "var(--popover)", color: "var(--popover-foreground)", border: "1px solid var(--border)", borderRadius: "6px", overflow: "hidden" },
  ".cm-tooltip.cm-tooltip-autocomplete > ul": { fontFamily: "var(--font-mono)", padding: "4px 0" },
  ".cm-tooltip.cm-tooltip-autocomplete > ul > li": { padding: "2px 8px" },
  ".cm-tooltip-autocomplete ul li[aria-selected]": { backgroundColor: "var(--accent)", color: "var(--accent-foreground)" },
})

/** The document's words, untyped so that one the language also offers is listed once. */
const documentWords: CompletionSource = async context => {
  const result = await completeAnyWord(context)
  return result && { ...result, options: result.options.map(({ label }) => ({ label })) }
}

export const completionSlot = new Compartment()
export function completion(automatic = false, source?: CompletionSource): Extension {
  return [
    autocompletion({ activateOnTyping: automatic, icons: false }),
    EditorState.languageData.of(() => [{ autocomplete: documentWords }, ...source ? [{ autocomplete: source }] : []]),
    completionTheme,
  ]
}

/** Replaces a selection with typed text in a transaction, because native replacement copies
 * syntax colors into inline styles the CSP blocks. Input handlers see the text first, so
 * `closeBrackets` wraps the selection in a bracket or quote. */
export const typeOverSelection = EditorView.domEventHandlers({ beforeinput(event, view) {
  const { state } = view
  if (state.readOnly || !event.cancelable || event.isComposing || view.composing || event.inputType !== "insertText" || event.data === null || state.selection.ranges.every(range => range.empty)) return false
  event.preventDefault()
  const text = event.data
  const insert = () => state.update(state.replaceSelection(text), { userEvent: "input.type", scrollIntoView: true })
  const { from, to } = state.selection.main
  if (!state.facet(EditorView.inputHandler).some(handler => handler(view, from, to, text, insert))) view.dispatch(insert())
  return true
} })

/** What every pane shows, read-only or not. */
export function reading({ path }: ReadingOptions): Extension {
  return [
    bracketMatching(), indentation, highlightSpecialChars({ addSpecialChars: HIDDEN_CHARACTERS }),
    MARKDOWN.test(path) ? [] : highlightTrailingWhitespace(), readingTheme,
  ]
}

/** What an editable pane adds to `reading`. `save` runs on Mod-s. */
export function editing({ path, save }: EditingOptions): Extension {
  const saveKey: KeyBinding[] = save ? [{ key: "Mod-s", run: () => { save(); return true } }] : []
  return [
    reading({ path }), history(), multiCursor, typeOverSelection, indentOnInput(), closeBrackets(), completionSlot.of(completion()),
    keymap.of([...saveKey, ...closeBracketsKeymap, ...editorKeymap, ...historyKeymap, indentWithTab]),
  ]
}
