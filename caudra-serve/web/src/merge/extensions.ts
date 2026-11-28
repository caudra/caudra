import { Facet, StateEffect, StateField, type EditorState, type Extension, type Range, type Text, type Transaction } from "@codemirror/state"
import { Decoration, EditorView, WidgetType, type DecorationSet } from "@codemirror/view"
import { invertedEffects } from "@codemirror/commands"

import type { MergeRegion } from "@/workbench/schema"
import { both, classify, combination, other, sidesOf, taken, toggle, type Inputs, type LineRange, type Side, type Take, type Tracked } from "./model"

const CURRENT_COLOR = "--git-added"
const INCOMING_COLOR = "--graph-current"
const BASE_COLOR = "--muted-foreground"
const RESOLVED_COLOR = "--git-added"
const UNRESOLVED_COLOR = "--destructive"
export const TAKE_LABELS: Record<Take, string> = {
  base: "Unresolved",
  current: "Accepted Current",
  incoming: "Accepted Incoming",
  "current+incoming": "Accepted Current, then Incoming",
  "incoming+current": "Accepted Incoming, then Current",
  combination: "Accepted Combination",
  edited: "Manually edited",
}
export const SIDE_LABELS: Record<Side, string> = { current: "Current", incoming: "Incoming" }
export const ACCEPT_BOTH = "Accept Both"
export const ACCEPT_COMBINATION = "Accept Combination"
export const RESET_CONFLICT = "Reset to Base"

/** What the Result merges, which its regions are measured against. */
export type MergeSource = { regions: MergeRegion[]; lines: Inputs }
/** A conflict region of the Result by its document positions. */
export type Placed = { index: number; from: number; to: number; take: Take }
export type Pane = Side | "base"
/** Changes the take of the conflict at `position` among the Result's conflicts. */
export type Accept = (position: number, change: (take: Take) => Take) => void

const EMPTY_SOURCE: MergeSource = { regions: [], lines: { base: [], current: [], incoming: [] } }
export const mergeSource = Facet.define<MergeSource, MergeSource>({ combine: values => values[0] ?? EMPTY_SOURCE })
export const placeRegions = StateEffect.define<readonly Placed[]>()
const combinations = new WeakMap<MergeRegion, string | null>()

function combined(region: MergeRegion, lines: Inputs): string | null {
  if (!combinations.has(region)) combinations.set(region, combination(region, lines))
  return combinations.get(region)!
}

/** Where 0-based line `line` starts, or the end for the line past the last. */
export function lineStart(doc: Text, line: number): number {
  return line < doc.lines ? doc.line(line + 1).from : doc.length
}

/** The 0-based line `position` is on, counting the end of a text without a final line break as the line past its last. */
export function lineIndex(doc: Text, position: number): number {
  return position === doc.length && doc.line(doc.lines).length > 0 ? doc.lines : doc.lineAt(position).number - 1
}

export function place(doc: Text, tracked: readonly Tracked[]): Placed[] {
  return tracked.map(({ index, lines: [start, end], take }) => ({ index, from: lineStart(doc, start), to: lineStart(doc, end), take }))
}

/** Follows the user's edits: each region keeps its text, and one an edit
 * touched takes whatever its new text matches. */
function follow(regions: readonly Placed[], transaction: Transaction): Placed[] {
  const { changes, state } = transaction
  const source = state.facet(mergeSource)
  const touched = new Set<number>()
  changes.iterChangedRanges((fromA, toA) => regions.forEach((region, position) => { if (fromA <= region.to && toA >= region.from) touched.add(position) }))
  return regions.map((region, position) => {
    const from = changes.mapPos(region.from, -1)
    const to = Math.max(from, changes.mapPos(region.to, region.from === region.to ? 1 : -1))
    const take = touched.has(position) ? classify(source.regions[region.index]!, source.lines, state.sliceDoc(from, to)) : region.take
    return { ...region, from, to, take }
  })
}

export const placed = StateField.define<readonly Placed[]>({
  create: () => [],
  update: (regions, transaction) => {
    for (const effect of transaction.effects) if (effect.is(placeRegions)) return effect.value
    return transaction.docChanged ? follow(regions, transaction) : regions
  },
})

/** Puts what `take` makes in the conflict at `position`, as one undo step. */
export function settle(view: EditorView, position: number, take: Take): boolean {
  const { state } = view
  const regions = state.field(placed)
  const region = regions[position]
  const source = state.facet(mergeSource)
  const text = region === undefined ? null : taken(source.regions[region.index]!, source.lines, take)
  if (region === undefined || text === null) return false
  const insert = state.toText(text)
  const shift = insert.length - (region.to - region.from)
  const next = regions.map((other, at) => at === position ? { ...other, to: other.from + insert.length, take } : at > position ? { ...other, from: other.from + shift, to: other.to + shift } : other)
  view.dispatch({ changes: { from: region.from, to: region.to, insert }, effects: placeRegions.of(next), userEvent: "input.merge" })
  return true
}

/** Puts `text` in the Result with its conflicts at `tracked`, as one undo step. */
export function replaceResult(view: EditorView, text: string, tracked: readonly Tracked[]) {
  const doc = view.state.toText(text)
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: doc }, effects: placeRegions.of(place(doc, tracked)), userEvent: "input.merge" })
}

function button(label: string, run: () => void, pressed?: boolean, title?: string): HTMLButtonElement {
  const element = document.createElement("button")
  element.type = "button"
  element.textContent = label
  if (pressed !== undefined) element.setAttribute("aria-pressed", String(pressed))
  if (title) element.title = title
  element.addEventListener("mousedown", event => event.preventDefault())
  element.addEventListener("click", run)
  return element
}

function group(position: number, state: string): HTMLDivElement {
  const row = document.createElement("div")
  row.className = "cm-merge-actions"
  row.dataset.state = state
  row.setAttribute("role", "group")
  row.setAttribute("aria-label", `Conflict ${position + 1}`)
  return row
}

const stateOf = (take: Take) => take === "base" ? "unresolved" : take === "edited" ? "edited" : "accepted"

class ResultActions extends WidgetType {
  readonly position: number
  readonly take: Take
  readonly combinable: boolean
  readonly editable: boolean

  constructor(position: number, take: Take, combinable: boolean, editable: boolean) {
    super()
    this.position = position
    this.take = take
    this.combinable = combinable
    this.editable = editable
  }

  eq(other: ResultActions) {
    return other.position === this.position && other.take === this.take && other.combinable === this.combinable && other.editable === this.editable
  }

  toDOM(view: EditorView) {
    const row = group(this.position, stateOf(this.take))
    const label = document.createElement("span")
    label.className = "cm-merge-state"
    label.textContent = TAKE_LABELS[this.take]
    row.append(label)
    if (!this.editable) return row
    if (this.combinable && this.take !== "combination") row.append(button(ACCEPT_COMBINATION, () => settle(view, this.position, "combination"), undefined, "Both sides' edits, which touch different lines"))
    if (this.take !== "base") row.append(button(RESET_CONFLICT, () => settle(view, this.position, "base")))
    return row
  }
}

const lineClass = (names: string) => Decoration.line({ class: `cm-merge-line ${names}` })
const RESULT_LINES = { unresolved: lineClass("cm-merge-unresolved"), accepted: lineClass("cm-merge-accepted"), edited: lineClass("cm-merge-edited") }

function lines(doc: Text, from: number, to: number, decoration: Decoration, into: Range<Decoration>[]) {
  if (to <= from) return
  for (let number = doc.lineAt(from).number, last = doc.lineAt(to - 1).number; number <= last; number++) into.push(decoration.range(doc.line(number).from))
}

function resultDecorations(state: EditorState): DecorationSet {
  const source = state.facet(mergeSource)
  const editable = !state.readOnly
  const ranges: Range<Decoration>[] = []
  state.field(placed).forEach((region, position) => {
    const combinable = combined(source.regions[region.index]!, source.lines) !== null
    ranges.push(Decoration.widget({ widget: new ResultActions(position, region.take, combinable, editable), block: true, side: -1 }).range(region.from))
    lines(state.doc, region.from, region.to, RESULT_LINES[stateOf(region.take)], ranges)
  })
  return Decoration.set(ranges, true)
}

const undoPlacement = invertedEffects.of(transaction => transaction.effects.some(effect => effect.is(placeRegions)) ? [placeRegions.of(transaction.startState.field(placed))] : [])

/** The Result: its conflicts tracked through edits and undo, each with its state above it, and while it
 * can be edited, its actions. */
export function resultExtension(source: MergeSource, start: readonly Placed[]): Extension {
  return [mergeSource.of(source), placed.init(() => start), undoPlacement, EditorView.decorations.compute([placed], resultDecorations), theme]
}

/** The takes of the Result's conflicts, by region index, which an input pane shows. */
export const showTakes = StateEffect.define<ReadonlyMap<number, { position: number; take: Take }>>()
const takes = StateField.define<ReadonlyMap<number, { position: number; take: Take }>>({
  create: () => new Map(),
  update: (value, transaction) => transaction.effects.reduce((current, effect) => effect.is(showTakes) ? effect.value : current, value),
})

class InputActions extends WidgetType {
  readonly side: Side
  readonly position: number
  readonly take: Take
  readonly accept: Accept

  constructor(side: Side, position: number, take: Take, accept: Accept) {
    super()
    this.side = side
    this.position = position
    this.take = take
    this.accept = accept
  }

  eq(other: InputActions) {
    return other.side === this.side && other.position === this.position && other.take === this.take
  }

  toDOM() {
    const { side, position, take, accept } = this
    const row = group(position, stateOf(take))
    const first = both(side)
    row.append(
      button(`Accept ${SIDE_LABELS[side]}`, () => accept(position, current => toggle(current, side)), sidesOf(take).includes(side)),
      button(ACCEPT_BOTH, () => accept(position, current => current === first ? "base" : first), take === first, `${SIDE_LABELS[side]} first, then ${SIDE_LABELS[other(side)]}`),
    )
    return row
  }
}

const CONFLICT_LINES: Record<Side, { open: Decoration; taken: Decoration }> = {
  current: { open: lineClass("cm-merge-current"), taken: lineClass("cm-merge-current cm-merge-taken") },
  incoming: { open: lineClass("cm-merge-incoming"), taken: lineClass("cm-merge-incoming cm-merge-taken") },
}
const BASE_LINES = lineClass("cm-merge-base")
const CHANGE_LINES = lineClass("cm-merge-change")

export function sideRange(region: MergeRegion, pane: Pane): LineRange {
  return pane === "current" ? region.ours : pane === "incoming" ? region.theirs : region.base
}

/** Whether `pane` shows a change in `region`: its own side's, or for the base, any. */
function changedIn(region: MergeRegion, pane: Pane): boolean {
  switch (region.kind) {
    case "unchanged": return false
    case "ours": return pane !== "incoming"
    case "theirs": return pane !== "current"
    default: return true
  }
}

function inputDecorations(pane: Pane, source: MergeSource, accept: Accept | null) {
  return (state: EditorState): DecorationSet => {
    const shown = state.field(takes)
    const ranges: Range<Decoration>[] = []
    source.regions.forEach((region, index) => {
      if (!changedIn(region, pane)) return
      const [start, end] = sideRange(region, pane)
      const from = lineStart(state.doc, start)
      const conflict = shown.get(index)
      if (region.kind !== "conflict" || pane === "base") {
        lines(state.doc, from, lineStart(state.doc, end), region.kind === "conflict" ? BASE_LINES : CHANGE_LINES, ranges)
        return
      }
      const taken = conflict !== undefined && (sidesOf(conflict.take).includes(pane) || conflict.take === "combination")
      lines(state.doc, from, lineStart(state.doc, end), CONFLICT_LINES[pane][taken ? "taken" : "open"], ranges)
      if (conflict !== undefined && accept !== null) ranges.push(Decoration.widget({ widget: new InputActions(pane, conflict.position, conflict.take, accept), block: true, side: -1 }).range(from))
    })
    return Decoration.set(ranges, true)
  }
}

/** An input pane: its changes tinted, and unless `accept` is null, Accept actions above each conflict in Incoming and Current. */
export function inputExtension(pane: Pane, source: MergeSource, accept: Accept | null): Extension {
  return [takes, EditorView.decorations.compute([takes], inputDecorations(pane, source, accept)), theme]
}

/** A tint over the line's own background, so the active line still shows through. */
const tint = (color: string, share: number) => {
  const mixed = `color-mix(in srgb, var(${color}) ${share}%, transparent)`
  return { backgroundImage: `linear-gradient(${mixed}, ${mixed})` }
}
const edge = (color: string) => ({ boxShadow: `inset 3px 0 0 var(${color})` })

const theme = EditorView.theme({
  ".cm-merge-current": tint(CURRENT_COLOR, 12),
  ".cm-merge-incoming": tint(INCOMING_COLOR, 12),
  ".cm-merge-current.cm-merge-taken": { ...tint(CURRENT_COLOR, 26), ...edge(CURRENT_COLOR) },
  ".cm-merge-incoming.cm-merge-taken": { ...tint(INCOMING_COLOR, 26), ...edge(INCOMING_COLOR) },
  ".cm-merge-base": tint(BASE_COLOR, 12),
  ".cm-merge-change": tint(BASE_COLOR, 7),
  ".cm-merge-unresolved": { ...tint(UNRESOLVED_COLOR, 10), ...edge(UNRESOLVED_COLOR) },
  ".cm-merge-accepted": { ...tint(RESOLVED_COLOR, 10), ...edge(RESOLVED_COLOR) },
  ".cm-merge-edited": { ...tint(INCOMING_COLOR, 10), ...edge(INCOMING_COLOR) },
  ".cm-merge-actions": { display: "flex", flexWrap: "wrap", alignItems: "center", gap: "2px", padding: "0 4px", fontFamily: "var(--font-sans)", fontSize: "0.75rem", color: "var(--muted-foreground)", borderTop: "1px dashed var(--border)" },
  ".cm-merge-actions[data-state=unresolved] > .cm-merge-state": { color: `var(${UNRESOLVED_COLOR})`, fontWeight: "600" },
  ".cm-merge-actions[data-state=accepted] > .cm-merge-state": { color: "var(--foreground)" },
  ".cm-merge-state": { padding: "2px 6px 2px 2px" },
  ".cm-merge-actions > button": { padding: "2px 6px", borderRadius: "4px", color: "inherit", touchAction: "manipulation" },
  ".cm-merge-actions > button[aria-pressed=true]": { color: "var(--foreground)", backgroundColor: "var(--accent)", fontWeight: "600" },
  "@media (pointer: coarse)": { ".cm-merge-actions > button": { minHeight: "44px" } },
  "@media (hover: hover)": { ".cm-merge-actions > button:hover": { color: "var(--foreground)", backgroundColor: "var(--accent)" } },
})
