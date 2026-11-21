import { Compartment, RangeSetBuilder, countColumn, type Extension } from "@codemirror/state"
import { Decoration, EditorView, ViewPlugin, type DecorationSet, type ViewUpdate } from "@codemirror/view"

/** The deepest hanging indent drawn, in columns. A deeper line hangs this far. */
export const MAX_WRAP_INDENT = 64
const LEADING_WHITESPACE = /^[ \t]*/
/** A word and the spaces after it, where `break-spaces` may wrap. */
const WRAP_TOKEN = /([^ ]*)( *)/g

/** How far the rows a wrap carries down hang, in columns: as deep as the line's own indent, as
 * VS Code's `wrappingIndent: "same"` does. An indent half the width or wider leaves too little
 * room for text, so then they start at the margin, as VS Code falls back. */
export function wrapIndent(text: string, tabSize: number, columns: number): number {
  const leading = LEADING_WHITESPACE.exec(text)![0]
  if (leading.length === text.length) return 0
  const width = countColumn(leading, tabSize)
  return width * 2 >= columns ? 0 : Math.min(width, MAX_WRAP_INDENT)
}

/** How many rows `text` takes across `columns`, wrapped as the editor's `white-space:
 * break-spaces` wraps it: only after a space, so a word moves down with the space after it, and
 * inside a word only where it is wider than a whole row. Rows after the first hang under
 * `wrapIndent`. `trailing` columns after the text never split, as an inline block does not. */
export function wrappedRows(text: string, tabSize: number, columns: number, trailing = 0): number {
  if (text.length + trailing <= columns) return 1
  const hung = columns - wrapIndent(text, tabSize, columns)
  let rows = 1, width = columns, free = columns
  const wrap = () => { rows++; width = free = hung }
  for (const [, word, spaces] of text.matchAll(WRAP_TOKEN)) {
    let left = word.length + Math.min(1, spaces.length)
    if (left > free && free < width) wrap()
    while (left > free) { left -= free; wrap() }
    free -= left
    for (left = spaces.length - Math.min(1, spaces.length); left > 0;) {
      if (!free) wrap()
      const fit = Math.min(free, left)
      free -= fit
      left -= fit
    }
  }
  if (trailing > free && free < width) wrap()
  return rows
}

/** The class that hangs a wrapped line `columns` deep, or none at the margin. */
export const wrapIndentClass = (columns: number) => columns > 0 ? `cm-wrap-indent-${columns}` : ""

/** How many columns of text fit across `view`. */
export const visibleColumns = (view: EditorView) => Math.floor(view.contentDOM.clientWidth / view.defaultCharacterWidth)

const lineIndents = Array.from({ length: MAX_WRAP_INDENT + 1 }, (_, columns) => Decoration.line({ class: wrapIndentClass(columns) }))

function indents(view: EditorView): DecorationSet {
  const builder = new RangeSetBuilder<Decoration>()
  const { doc, tabSize } = view.state
  const columns = visibleColumns(view)
  for (const { from, to } of view.visibleRanges) {
    for (let at = from; at <= to;) {
      const line = doc.lineAt(at)
      const indent = wrapIndent(line.text, tabSize, columns)
      if (indent > 0) builder.add(line.from, line.from, lineIndents[indent])
      at = line.to + 1
    }
  }
  return builder.finish()
}

const wrappedIndent = ViewPlugin.fromClass(class {
  decorations: DecorationSet
  constructor(view: EditorView) { this.decorations = indents(view) }
  update(update: ViewUpdate) {
    if (update.docChanged || update.viewportChanged || update.geometryChanged) this.decorations = indents(update.view)
  }
}, { decorations: plugin => plugin.decorations })

/** Each hanging depth as a class, since the page's CSP refuses inline styles. A row starts
 * `--cm-line-pad` in, the editor's own line padding, and the rows after it hang deeper. */
const indentTheme = EditorView.theme(Object.fromEntries(Array.from({ length: MAX_WRAP_INDENT }, (_, index) => {
  const hang = wrapIndentClass(index + 1)
  return [
    `.cm-content .cm-line.${hang}, .cm-content .dv-deleted-line.${hang}`,
    { paddingLeft: `calc(var(--cm-line-pad, 6px) + ${index + 1}ch)`, textIndent: `-${index + 1}ch` },
  ]
})))

/** Long lines wrapped at the editor's edge, with their rows hanging under the line's indent. */
export const wordWrap = (on: boolean): Extension => on ? [EditorView.lineWrapping, wrappedIndent, indentTheme] : []

/** Where an editor keeps `wordWrap`, so the setting can change it in place. */
export const wrapSlot = new Compartment()

export function setWordWrap(view: EditorView, on: boolean) {
  view.dispatch({ effects: wrapSlot.reconfigure(wordWrap(on)) })
}
