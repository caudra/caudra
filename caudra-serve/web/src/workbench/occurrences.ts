import { CharCategory, StateEffect, StateField, Transaction, type EditorState, type Extension, type Text } from "@codemirror/state"
import { Decoration, EditorView, ViewPlugin, type DecorationSet, type ViewUpdate } from "@codemirror/view"
import { SearchCursor } from "@codemirror/search"

/** CodeMirror's own bounds: a longer selection, or more matches on screen, highlights nothing. */
const MAX_QUERY_LENGTH = 200
export const MAX_MATCHES = 100
export const OCCURRENCE_CLASS = "cm-selectionMatch"
export const OCCURRENCE_BACKGROUND = "color-mix(in srgb, var(--primary) 12%, transparent)"
const VISIBLE = /\S/

/** What the editor highlights every match of: the word at the cursor, or the selected text. */
export type Occurrence = { text: string; wholeWord: boolean }
export type Match = { from: number; to: number }
type Categorize = (char: string) => CharCategory

export function selectedOccurrence(state: EditorState): Occurrence | null {
  const { ranges, main } = state.selection
  if (ranges.length > 1) return null
  if (main.empty) {
    const word = state.wordAt(main.head)
    return word && { text: state.sliceDoc(word.from, word.to), wholeWord: true }
  }
  const text = state.sliceDoc(main.from, main.to)
  return text.length <= MAX_QUERY_LENGTH && VISIBLE.test(text) ? { text, wholeWord: false } : null
}

/** Sets the occurrence an editor highlights, as its sibling in a split diff does. */
export const shareOccurrence = StateEffect.define<Occurrence | null>()

const same = (one: Occurrence | null, other: Occurrence | null) => one?.text === other?.text && one?.wholeWord === other?.wholeWord

/** Follows selections the user makes. A selection set by code, such as a jump to a line, clears it. */
export const occurrence = StateField.define<Occurrence | null>({
  create: () => null,
  update(value, transaction) {
    for (const effect of transaction.effects) if (effect.is(shareOccurrence)) return effect.value
    if (!transaction.selection) return value
    const next = transaction.annotation(Transaction.userEvent) === undefined ? null : selectedOccurrence(transaction.state)
    return same(value, next) ? value : next
  },
})

/** The matches of `query` from `from` to `to`, a word query only where it stands as a whole
 * word, or null when there are more than `limit`. */
export function findOccurrences(doc: Text, query: Occurrence, from: number, to: number, categorize: Categorize, limit = MAX_MATCHES): Match[] | null {
  const word = (at: number) => categorize(doc.sliceString(at, at + 1)) === CharCategory.Word
  const matches: Match[] = []
  const cursor = new SearchCursor(doc, query.text, from, to)
  while (!cursor.next().done) {
    const { from: start, to: end } = cursor.value
    if (query.wholeWord && ((start > 0 && word(start - 1)) || (end < doc.length && word(end)))) continue
    if (matches.push({ from: start, to: end }) > limit) return null
  }
  return matches
}

const matchMark = Decoration.mark({ class: OCCURRENCE_CLASS })

function marks(view: EditorView): DecorationSet {
  const { state } = view
  const query = state.field(occurrence)
  if (!query) return Decoration.none
  const found: Match[] = []
  for (const { from, to } of view.visibleRanges) {
    const matches = findOccurrences(state.doc, query, from, to, state.charCategorizer(from), MAX_MATCHES - found.length)
    if (!matches) return Decoration.none
    found.push(...matches)
  }
  const { main } = state.selection
  return Decoration.set(found.filter(match => main.empty || match.to <= main.from || match.from >= main.to).map(match => matchMark.range(match.from, match.to)))
}

export const occurrenceChanged = (update: ViewUpdate) => update.startState.field(occurrence) !== update.state.field(occurrence)

const occurrenceMarks = ViewPlugin.fromClass(class {
  decorations: DecorationSet
  constructor(view: EditorView) { this.decorations = marks(view) }
  update(update: ViewUpdate) {
    if (update.docChanged || update.viewportChanged || update.selectionSet || occurrenceChanged(update)) this.decorations = marks(update.view)
  }
}, { decorations: plugin => plugin.decorations })

/** Highlights every match on screen of the word at the cursor or of the selection, as VS Code does. */
export const occurrences: Extension = [
  occurrence,
  occurrenceMarks,
  EditorView.theme({ [`.${OCCURRENCE_CLASS}`]: { backgroundColor: OCCURRENCE_BACKGROUND } }),
]

/** Hands each occurrence the user picks here to `sibling`, so both sides of a split diff highlight it. */
export const mirrorOccurrences = (sibling: () => EditorView | null): Extension => EditorView.updateListener.of(update => {
  if (!occurrenceChanged(update) || update.transactions.some(transaction => transaction.effects.some(effect => effect.is(shareOccurrence)))) return
  sibling()?.dispatch({ effects: shareOccurrence.of(update.state.field(occurrence)) })
})
