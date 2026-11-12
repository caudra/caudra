import { indentUnit } from "@codemirror/language"
import { EditorState, StateField, Transaction, type Text } from "@codemirror/state"

const SAMPLED_LINES = 1000
const SPACE_WIDTHS = [2, 4, 8]
const DEFAULT_WIDTH = 2
const TAB = "\t"
const TAB_SIZE = 4

export type Indentation = { unit: string }

/** Reads the indentation from the first lines of `doc`: tabs when more lines start with a tab
 * than with a space, otherwise the most common step in from one line's spaces to the next. */
export function detectIndentation(doc: Text): Indentation {
  let tabbed = 0
  let spaced = 0
  let previous = 0
  const steps = new Map<number, number>()
  for (const line of doc.iterLines(1, Math.min(doc.lines, SAMPLED_LINES) + 1)) {
    if (line.trim() === "") continue
    if (line.startsWith(TAB)) { tabbed++; continue }
    const spaces = line.length - line.trimStart().length
    if (spaces > 0) spaced++
    const step = spaces - previous
    if (SPACE_WIDTHS.includes(step)) steps.set(step, (steps.get(step) ?? 0) + 1)
    previous = spaces
  }
  if (tabbed > spaced) return { unit: TAB }
  const width = SPACE_WIDTHS.reduce((best, candidate) => (steps.get(candidate) ?? 0) > (steps.get(best) ?? 0) ? candidate : best, DEFAULT_WIDTH)
  return { unit: " ".repeat(width) }
}

/** Sets the indent unit and tab width from the text, again whenever it is replaced by anything
 * other than an edit, such as a reload from disk. */
export const indentation = StateField.define<string>({
  create: state => detectIndentation(state.doc).unit,
  update: (unit, transaction) => transaction.docChanged && transaction.annotation(Transaction.userEvent) === undefined ? detectIndentation(transaction.newDoc).unit : unit,
  provide: field => [indentUnit.from(field), EditorState.tabSize.from(field, unit => unit === TAB ? TAB_SIZE : unit.length)],
})
