import { EditorSelection, EditorState, Facet, RangeSetBuilder, StateField, type Extension, type Text, type Transaction } from "@codemirror/state"
import { Decoration, EditorView, ViewPlugin, WidgetType, showPanel, type Command, type DecorationSet, type Panel, type ViewUpdate } from "@codemirror/view"
import { isolateHistory } from "@codemirror/commands"

/** A marker is seven of one character at the start of a line, then a space or the line's end. */
const MARKER = /^([<|=>])\1{6}(?:[ \t]|\r?$)/
const START = "<"
const BASE = "|"
const SEPARATOR = "="
const END = ">"
const CURRENT_COLOR = "--git-added"
const INCOMING_COLOR = "--graph-current"
const BASE_COLOR = "--muted-foreground"
const ACTIONS: [string, Resolution][] = [["Accept Current", "current"], ["Accept Incoming", "incoming"], ["Accept Both", "both"]]
const TINTS = {
  start: Decoration.line({ class: "cm-conflict-marker cm-conflict-current-marker" }),
  current: Decoration.line({ class: "cm-conflict-current" }),
  middle: Decoration.line({ class: "cm-conflict-marker" }),
  base: Decoration.line({ class: "cm-conflict-base" }),
  incoming: Decoration.line({ class: "cm-conflict-incoming" }),
  end: Decoration.line({ class: "cm-conflict-marker cm-conflict-incoming-marker" }),
}

/** A conflict block by the line starts of its marker lines. `base` is the diff3 `|||||||` line. */
export type Conflict = { start: number; base: number | null; separator: number; end: number }
type Resolution = "current" | "incoming" | "both"

type Section = "current" | "base" | "incoming"
type Open = { start: number; base: number | null; separator: number | null }

function marker(text: string): string | null {
  return MARKER.exec(text)?.[1] ?? null
}

/** Every complete conflict block in `doc`, in order. A start marker inside an open block starts
 * the block again, an end marker before the separator drops it, and an unterminated block is
 * left out. */
export function parseConflicts(doc: Text): Conflict[] {
  const conflicts: Conflict[] = []
  let open: Open | null = null
  let from = 0
  for (const iterator = doc.iterLines(); !iterator.next().done; from += iterator.value.length + 1) {
    const kind = marker(iterator.value)
    if (kind === START) open = { start: from, base: null, separator: null }
    else if (!open) continue
    else if (kind === BASE && open.separator === null && open.base === null) open.base = from
    else if (kind === SEPARATOR && open.separator === null) open.separator = from
    else if (kind === END) {
      if (open.separator !== null) conflicts.push({ start: open.start, base: open.base, separator: open.separator, end: from })
      open = null
    }
  }
  return conflicts
}

const markers = (conflict: Conflict) => [conflict.start, conflict.base, conflict.separator, conflict.end].filter(line => line !== null)

function holdsMarker(doc: Text, from: number, to: number): boolean {
  for (let number = doc.lineAt(from).number, last = doc.lineAt(to).number; number <= last; number++) if (marker(doc.line(number).text)) return true
  return false
}

/** Parses again only when a change touches a marker line, before or after it; otherwise the
 * marker lines just move. */
function update(conflicts: readonly Conflict[], transaction: Transaction): readonly Conflict[] {
  const before = transaction.startState.doc
  let touched = false
  transaction.changes.iterChangedRanges((fromA, toA, fromB, toB) => {
    touched ||= conflicts.some(conflict => markers(conflict).some(line => line <= toA && before.lineAt(line).to >= fromA)) || holdsMarker(transaction.newDoc, fromB, toB)
  })
  if (touched) return parseConflicts(transaction.newDoc)
  const map = (line: number) => transaction.changes.mapPos(line)
  return conflicts.map(({ start, base, separator, end }) => ({ start: map(start), base: base === null ? null : map(base), separator: map(separator), end: map(end) }))
}

export const conflicts = StateField.define<readonly Conflict[]>({
  create: state => parseConflicts(state.doc),
  update: (value, transaction) => transaction.docChanged ? update(value, transaction) : value,
})

/** Opens the merge editor at the conflict with this index. Without a handler there is no Compare action. */
export const compareConflict = Facet.define<(index: number) => void, ((index: number) => void) | null>({ combine: handlers => handlers[0] ?? null })

const after = (doc: Text, line: number) => doc.lineAt(line).to + 1

function sections(doc: Text, { start, base, separator, end }: Conflict): Record<Section, [number, number]> {
  return { current: [after(doc, start), base ?? separator], base: [base === null ? separator : after(doc, base), separator], incoming: [after(doc, separator), end] }
}

/** Replaces the block with the sides `resolution` keeps, as one undo step. */
function resolve(view: EditorView, index: number, resolution: Resolution): boolean {
  const { doc } = view.state
  const conflict = view.state.field(conflicts)[index]
  if (!conflict) return false
  const parts = sections(doc, conflict)
  const kept = resolution === "both" ? [parts.current, parts.incoming] : [parts[resolution]]
  let insert = kept.map(([from, to]) => doc.slice(from, to)).reduce((text, part) => text.append(part))
  const last = doc.lineAt(conflict.end)
  const to = Math.min(last.to + 1, doc.length)
  if (to === last.to && insert.length > 0 && insert.line(insert.lines).length === 0) insert = insert.slice(0, insert.length - 1)
  view.dispatch({ changes: { from: conflict.start, to, insert }, selection: { anchor: conflict.start }, annotations: isolateHistory.of("full"), userEvent: "input", scrollIntoView: true })
  return true
}

function jump(view: EditorView, forward: boolean): boolean {
  const all = view.state.field(conflicts, false)
  if (!all?.length) return false
  const head = view.state.selection.main.head
  const target = forward ? all.find(conflict => conflict.start > head) ?? all[0] : all.findLast(conflict => conflict.start < head) ?? all[all.length - 1]
  view.dispatch({ selection: EditorSelection.cursor(target.start), effects: EditorView.scrollIntoView(target.start, { y: "center" }) })
  view.focus()
  return true
}

const nextConflict: Command = view => jump(view, true)
const previousConflict: Command = view => jump(view, false)

function button(label: string, run: () => void): HTMLButtonElement {
  const element = document.createElement("button")
  element.type = "button"
  element.textContent = label
  element.addEventListener("mousedown", event => event.preventDefault())
  element.addEventListener("click", run)
  return element
}

class ConflictActions extends WidgetType {
  readonly index: number
  readonly editable: boolean
  readonly comparable: boolean

  constructor(index: number, editable: boolean, comparable: boolean) {
    super()
    this.index = index
    this.editable = editable
    this.comparable = comparable
  }

  eq(other: ConflictActions) {
    return other.index === this.index && other.editable === this.editable && other.comparable === this.comparable
  }

  toDOM(view: EditorView) {
    const row = document.createElement("div")
    row.className = "cm-conflict-actions"
    row.setAttribute("role", "group")
    row.setAttribute("aria-label", `Conflict ${this.index + 1}`)
    if (this.editable) row.append(...ACTIONS.map(([label, resolution]) => button(label, () => resolve(view, this.index, resolution))))
    if (this.comparable) row.append(button("Compare", () => view.state.facet(compareConflict)?.(this.index)))
    return row
  }
}

function actions(state: EditorState): DecorationSet {
  const editable = !state.readOnly
  const comparable = state.facet(compareConflict) !== null
  if (!editable && !comparable) return Decoration.none
  return Decoration.set(state.field(conflicts).map((conflict, index) => Decoration.widget({ widget: new ConflictActions(index, editable, comparable), block: true, side: -1 }).range(conflict.start)))
}

function tintAt({ start, base, separator, end }: Conflict, from: number): Decoration {
  if (from === start) return TINTS.start
  if (from === end) return TINTS.end
  if (from === base || from === separator) return TINTS.middle
  if (from < (base ?? separator)) return TINTS.current
  return from < separator ? TINTS.base : TINTS.incoming
}

/** Tints each visible line of a block by its marker or side. */
function tints(view: EditorView): DecorationSet {
  const { doc } = view.state
  const builder = new RangeSetBuilder<Decoration>()
  const { from: top, to: bottom } = view.viewport
  for (const conflict of view.state.field(conflicts)) {
    const last = doc.lineAt(Math.min(conflict.end, bottom)).number
    for (let number = doc.lineAt(Math.max(conflict.start, top)).number; number <= last; number++) {
      const { from } = doc.line(number)
      builder.add(from, from, tintAt(conflict, from))
    }
  }
  return builder.finish()
}

const tinting = ViewPlugin.fromClass(class {
  decorations: DecorationSet
  constructor(view: EditorView) {
    this.decorations = tints(view)
  }
  update(update: ViewUpdate) {
    if (update.docChanged || update.viewportChanged) this.decorations = tints(update.view)
  }
}, { decorations: plugin => plugin.decorations })

const count = (total: number) => `${total} ${total === 1 ? "conflict" : "conflicts"}`

/** "N conflicts" with Previous and Next, below the editor while the text holds conflicts. */
function statusPanel(view: EditorView): Panel {
  const dom = document.createElement("div")
  dom.className = "cm-conflict-status"
  dom.setAttribute("role", "status")
  const label = document.createElement("span")
  label.textContent = count(view.state.field(conflicts).length)
  const previous = button("Previous", () => previousConflict(view))
  previous.setAttribute("aria-label", "Previous conflict")
  const next = button("Next", () => nextConflict(view))
  next.setAttribute("aria-label", "Next conflict")
  dom.append(label, previous, next)
  return {
    dom, top: false,
    update: update => { if (update.docChanged) label.textContent = count(update.state.field(conflicts).length) },
  }
}

/** A tint over the line's own background, so the active line still shows through. */
const tint = (color: string, share: number) => {
  const mixed = `color-mix(in srgb, var(${color}) ${share}%, transparent)`
  return { backgroundImage: `linear-gradient(${mixed}, ${mixed})` }
}

const theme = EditorView.theme({
  ".cm-conflict-current": tint(CURRENT_COLOR, 14),
  ".cm-conflict-base": tint(BASE_COLOR, 10),
  ".cm-conflict-incoming": tint(INCOMING_COLOR, 14),
  ".cm-conflict-marker": { color: "var(--muted-foreground)", ...tint(BASE_COLOR, 16) },
  ".cm-conflict-current-marker": tint(CURRENT_COLOR, 30),
  ".cm-conflict-incoming-marker": tint(INCOMING_COLOR, 30),
  ".cm-conflict-actions, .cm-conflict-status": { display: "flex", flexWrap: "wrap", alignItems: "center", fontFamily: "var(--font-sans)", fontSize: "0.75rem", color: "var(--muted-foreground)" },
  ".cm-conflict-actions": { padding: "0 4px" },
  ".cm-conflict-status": { gap: "4px", padding: "2px 8px" },
  ".cm-conflict-status > span": { marginRight: "4px" },
  ".cm-conflict-actions > button, .cm-conflict-status > button": { padding: "2px 6px", borderRadius: "4px", color: "inherit", touchAction: "manipulation" },
  ".cm-conflict-actions > button + button::before": { content: "'|'", position: "relative", left: "-7px", color: "var(--border)", pointerEvents: "none" },
  "@media (pointer: coarse)": { ".cm-conflict-actions > button, .cm-conflict-status > button": { minHeight: "44px" } },
  "@media (hover: hover)": { ".cm-conflict-actions > button:hover, .cm-conflict-status > button:hover": { color: "var(--foreground)", backgroundColor: "var(--accent)" } },
  ".cm-panels": { backgroundColor: "var(--muted)", color: "var(--foreground)" },
  ".cm-panels-bottom": { borderTop: "1px solid var(--border)" },
})

/** Conflict markers in any text: tinted sides, Accept Current, Incoming or Both above each
 * block, and a count with Previous and Next below the editor. */
export const conflictMarkers: Extension = [
  conflicts, tinting, theme,
  EditorView.decorations.compute([conflicts, compareConflict, EditorState.readOnly], actions),
  showPanel.compute([conflicts], state => state.field(conflicts).length ? statusPanel : null),
]
