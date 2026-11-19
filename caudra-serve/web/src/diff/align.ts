import { StateEffect, StateField, type Range } from "@codemirror/state"
import { BlockType, Decoration, EditorView, type DecorationSet, type ViewUpdate } from "@codemirror/view"

import { DELETED_SIDE, GAP_SIDE, SpacerWidget, blockBefore } from "./editor"
import type { Alignment, Side } from "./model"

/** Below this, two lines already start level. */
const EPSILON = 0.01
/** Spacers within this of the ones drawn are left alone, so measuring settles. */
const TOLERANCE = 1
const SIDES = ["old", "new"] as const

const setSpacers = StateEffect.define<DecorationSet>()

/** The spacers that keep a wrapped split diff's paired lines level. */
export const spacers = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, transaction) {
    for (const effect of transaction.effects) if (effect.is(setSpacers)) return effect.value
    return value.map(transaction.changes)
  },
  provide: field => EditorView.decorations.from(field),
})

export const clearSpacers = setSpacers.of(Decoration.none)

const spacerHeight = (decoration: Decoration) => (decoration.spec.widget as SpacerWidget).height
const atEnd = (decoration: Decoration) => (decoration.spec.side as number) > 0

/** Where line `pos` starts its text, below the widgets above it. */
export function textTop(view: EditorView, pos: number) {
  const block = view.lineBlockAt(pos)
  const parts = Array.isArray(block.type) ? block.type : [block]
  return (parts.find(part => part.type === BlockType.Text) ?? block).top
}

function same(a: DecorationSet, b: DecorationSet) {
  if (a.size !== b.size) return false
  for (let left = a.iter(), right = b.iter(); left.value; left.next(), right.next()) {
    if (left.from !== right.from || Math.abs(spacerHeight(left.value) - spacerHeight(right.value!)) > TOLERANCE) return false
  }
  return true
}

/** Measures both sides and pads each anchor's line on the side where it starts higher, so it
 * starts level with its pair. A spacer sits above the line, unless the rows before it are only
 * the other side's and open a hunk, where it sits below the hunk's header. Where a side has not
 * rendered an anchor, its heights are only estimated, and changing a spacer there has CodeMirror
 * estimate the lines on both sides of it again, so the sides would never settle: such an anchor
 * keeps the spacers drawn for it, and gets one only while it has none. */
export function align(views: Record<Side, EditorView>, { anchors, starts }: Alignment) {
  const built = { old: [] as Range<Decoration>[], new: [] as Range<Decoration>[] }
  const drawn = { old: views.old.state.field(spacers).iter(), new: views.new.state.field(spacers).iter() }
  const offset = { old: 0, new: 0 }
  const previous = { old: 0, new: 0 }
  anchors.forEach((anchor, index) => {
    const last = index === anchors.length - 1
    if (!last && SIDES.some(side => anchor[side] > views[side].state.doc.lines)) return
    const at = { old: null as number | null, new: null as number | null }
    const passed = { old: [] as Range<Decoration>[], new: [] as Range<Decoration>[] }
    let rendered = true
    for (const side of SIDES) {
      const view = views[side]
      const pos = at[side] = last ? null : view.state.doc.line(anchor[side]).from
      const spacer = drawn[side]
      while (spacer.value && (pos === null || (spacer.from <= pos && !atEnd(spacer.value)))) {
        offset[side] -= spacerHeight(spacer.value)
        passed[side].push(spacer.value.range(spacer.from))
        spacer.next()
      }
      rendered &&= pos === null ? view.viewport.to === view.state.doc.length : pos >= view.viewport.from && pos <= view.viewport.to
    }
    if (!rendered && (passed.old.length || passed.new.length)) {
      for (const side of SIDES) {
        built[side].push(...passed[side])
        offset[side] += passed[side].reduce((sum, spacer) => sum + spacerHeight(spacer.value), 0)
      }
      Object.assign(previous, anchor)
      return
    }
    const top = (side: Side) => { const pos = at[side]; return (pos === null ? views[side].contentHeight : textTop(views[side], pos)) + offset[side] }
    const difference = top("old") - top("new")
    if (Math.abs(difference) > EPSILON) {
      const side: Side = difference < 0 ? "old" : "new"
      const line = anchor[side]
      const opening = previous[side] + 1 === line && starts[side].has(line)
      offset[side] += Math.abs(difference)
      built[side].push(blockBefore(views[side].state.doc, line, new SpacerWidget(Math.abs(difference)), opening ? DELETED_SIDE : GAP_SIDE))
    }
    Object.assign(previous, anchor)
  })
  for (const side of SIDES) {
    const next = Decoration.set(built[side], true)
    if (!same(next, views[side].state.field(spacers))) views[side].dispatch({ effects: setSpacers.of(next) })
  }
}

/** Whether `update` is `align` setting spacers, which needs no aligning again. */
export const setsSpacers = (update: ViewUpdate) => update.transactions.some(transaction => transaction.effects.some(effect => effect.is(setSpacers)))
