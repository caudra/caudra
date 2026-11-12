import { codeFolding, foldAll, foldable, foldedRanges, foldEffect, foldKeymap, language, syntaxTree, unfoldAll, unfoldEffect } from "@codemirror/language"
import { RangeSet, RangeSetBuilder, type EditorState, type Extension } from "@codemirror/state"
import { EditorView, GutterMarker, ViewPlugin, gutter, keymap, type BlockInfo, type KeyBinding, type PluginValue, type ViewUpdate } from "@codemirror/view"

import { gutterButtons } from "./gutter-buttons"

const MARKER = "cm-fold-marker"
const FOLDED = "cm-fold-closed"
const UNFOLD = "Unfold"
const PLACEHOLDER_TEXT = "…"
const MARKER_WIDTH = "16px"
const TOUCH_TARGET = "44px"

type Span = { from: number; to: number }

/** The first folded range that touches positions `from` to `to`. */
export function foldAt(state: EditorState, from: number, to: number): Span | null {
  let found = null as Span | null
  foldedRanges(state).between(from, to, (start, end) => { found = { from: start, to: end }; return false })
  return found
}

const lineSpan = (state: EditorState, { from, to }: Span) => `${state.doc.lineAt(from).number}–${state.doc.lineAt(to).number}`

/** A chevron that folds or unfolds the lines it names. The keys do the same, so it stays out of the tab order. */
class FoldMarker extends GutterMarker {
  readonly folded: boolean
  readonly lines: string
  constructor(folded: boolean, lines: string) { super(); this.folded = folded; this.lines = lines }
  eq(other: FoldMarker) { return this.folded === other.folded && this.lines === other.lines }
  toDOM() {
    const button = document.createElement("button")
    const label = `${this.folded ? UNFOLD : "Fold"} lines ${this.lines}`
    button.type = "button"
    button.tabIndex = -1
    button.className = this.folded ? `${MARKER} ${FOLDED}` : MARKER
    button.setAttribute("aria-label", label)
    button.title = label
    return button
  }
}

function buildMarkers(view: EditorView) {
  const { state } = view
  const builder = new RangeSetBuilder<FoldMarker>()
  for (const line of view.viewportLineBlocks) {
    const folded = foldAt(state, line.from, line.to)
    const span = folded ?? foldable(state, line.from, line.to)
    if (span) builder.add(line.from, line.from, new FoldMarker(folded !== null, lineSpan(state, span)))
  }
  return builder.finish()
}

class FoldMarkers implements PluginValue {
  markers: RangeSet<FoldMarker>
  constructor(view: EditorView) { this.markers = buildMarkers(view) }
  update(update: ViewUpdate) {
    if (update.docChanged || update.viewportChanged || foldedRanges(update.state) !== foldedRanges(update.startState)
      || syntaxTree(update.state) !== syntaxTree(update.startState) || update.state.facet(language) !== update.startState.facet(language)) this.markers = buildMarkers(update.view)
  }
}

const markers = ViewPlugin.fromClass(FoldMarkers)

function toggleLine(view: EditorView, line: BlockInfo) {
  const folded = foldAt(view.state, line.from, line.to)
  const span = folded ?? foldable(view.state, line.from, line.to)
  if (!span) return false
  view.dispatch({ effects: [(folded ? unfoldEffect : foldEffect).of(span), EditorView.announce.of(`${folded ? "Unfolded" : "Folded"} lines ${lineSpan(view.state, span)}`)] })
  return true
}

/** The `…` in place of folded lines: a button that unfolds them, without taking focus from the text. */
function placeholder(_: EditorView, unfold: (event: Event) => void) {
  const button = document.createElement("button")
  button.type = "button"
  button.className = "cm-foldPlaceholder"
  button.textContent = PLACEHOLDER_TEXT
  button.setAttribute("aria-label", UNFOLD)
  button.title = UNFOLD
  button.onmousedown = event => event.preventDefault()
  button.onclick = unfold
  return button
}

/** CodeMirror's fold keys, and VS Code's chords to fold and unfold everything, which also keep
 * the browser's Ctrl+0 and Ctrl+J. */
export const foldKeys: readonly KeyBinding[] = [
  ...foldKeymap,
  { key: "Mod-k Mod-0", run: foldAll, preventDefault: true },
  { key: "Mod-k Mod-j", run: unfoldAll, preventDefault: true },
]

const theme = EditorView.theme({
  ".cm-fold-gutter": { minWidth: MARKER_WIDTH },
  ".cm-fold-gutter .cm-gutterElement": { padding: 0 },
  [`.${MARKER}`]: {
    display: "flex", alignItems: "center", justifyContent: "center", width: "100%", height: "100%", minWidth: 0, minHeight: 0, padding: 0,
    color: "var(--muted-foreground)", cursor: "pointer", touchAction: "manipulation",
  },
  [`.${MARKER}::before`]: {
    content: '""', width: "6px", height: "6px", borderRight: "1.5px solid currentColor", borderBottom: "1.5px solid currentColor",
    transform: "translateY(-25%) rotate(45deg)",
  },
  [`.${FOLDED}::before`]: { transform: "translateX(-25%) rotate(-45deg)" },
  [`.${FOLDED}, .${MARKER}:hover`]: { color: "var(--foreground)" },
  ".cm-foldPlaceholder": {
    minWidth: 0, minHeight: 0, margin: "0 4px", padding: "0 6px", border: "none", boxShadow: "inset 0 0 0 1px var(--border)", borderRadius: "4px",
    color: "var(--muted-foreground)", backgroundColor: "var(--muted)", cursor: "pointer", touchAction: "manipulation",
  },
  ".cm-foldPlaceholder:hover": { color: "var(--foreground)", backgroundColor: "var(--accent)" },
  "@media (hover: hover) and (pointer: fine)": {
    [`.${MARKER}:not(.${FOLDED})`]: { opacity: 0 },
    [`.cm-gutters:hover .${MARKER}, .${MARKER}:focus-visible`]: { opacity: 1 },
  },
  "@media (pointer: coarse)": {
    ".cm-fold-gutter": { minWidth: TOUCH_TARGET },
    [`.${MARKER}`]: { position: "relative", top: "50%", height: TOUCH_TARGET, transform: "translateY(-50%)" },
    ".cm-foldPlaceholder": { padding: "0 12px" },
  },
})

/** Folding as in VS Code: a chevron beside each foldable line, shown while the pointer is over the
 * gutters or always on a touch screen, and folded lines shown as a `…` that unfolds them. */
export const folding: Extension = [
  codeFolding({ placeholderDOM: placeholder }), markers,
  gutter({
    class: "cm-fold-gutter",
    markers: view => view.plugin(markers)?.markers ?? RangeSet.empty,
    domEventHandlers: {
      mousedown: (_, __, event) => event.target instanceof Element && event.target.closest(`.${MARKER}`) !== null,
      click: toggleLine,
    },
  }),
  keymap.of(foldKeys), gutterButtons, theme,
]
