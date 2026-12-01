/** The pinned IronCalc's function that reads a formula's references, and gives each a color and the
 * range the grid boxes in that color, as `{ html, activeRanges }`. */
export const REFERENCES = "Cn"
const PACKAGE_ENTRY = /[\\/]@ironcalc[\\/]workbook[\\/]dist[\\/]ironcalc\.js$/
const EMPTY_RANGES = "activeRanges: [],"
/** The attribute of an element around a read-only workbook, in which the grid boxes the references
 * of the selected cell's formula. */
export const SELECTION_REFERENCES = "data-selection-references"
export const NEVER_EDITED = "The build bundled no IronCalc entry the edit-start edit recognises, so a cell entered for editing would show its formula's references only after the first keystroke, and a cell selected in a read-only view none"

/** An edit of the pinned entry: the code before `EMPTY_RANGES`, the model and the text whose
 * references fill the list in its place, and the code after it as found and as left. A `kept` one
 * changes nothing and only checks the code it names is still there, and a `found` one replaces it
 * with `made`. */
type Edit =
  | { what: string; before: string; model: string; text: string; after?: readonly [string, string] }
  | { what: string; kept: string }
  | { what: string; found: string; made: string }

const EDITS: readonly Edit[] = [
  {
    what: "fills each keystroke's reference list from what the cell holds",
    kept: `let a = ${REFERENCES}(n, r);\n\t\tr === "" && s === "cell" && (t.mode = "accept"), o.setEditingCell(t), o.setActiveRanges(a.activeRanges)`,
  },
  {
    what: "hands the formula bar what it shows and a redraw of the grid",
    kept: "function In(e) {\n\tlet { cellAddress: t, formulaValue: n, model: r, onChange: i, onTextUpdated: a, workbookState: o } = e,",
  },
  {
    what: "starts editing the selected cell on F2",
    before:
      'onCellEditStart: () => {\n\t\t\tlet { sheet: e, row: r, column: i } = t.getSelectedView(), a = t.getCellContent(e, r, i), { width: o, height: s } = an(t, e, r, i);\n\t\t\tn.setEditingCell({\n\t\t\t\tsheet: e,\n\t\t\t\trow: r,\n\t\t\t\tcolumn: i,\n\t\t\t\ttext: a,\n\t\t\t\tcursorStart: a.length,\n\t\t\t\tcursorEnd: a.length,\n\t\t\t\treferencedRange: null,\n\t\t\t\tfocus: "cell",\n\t\t\t\t',
    model: "t",
    text: "a",
  },
  {
    what: "starts editing the selected cell on a double-click",
    before:
      'onDoubleClick: (t) => {\n\t\t\t\t\tif (!ue) return;\n\t\t\t\t\tlet { sheet: n, row: r, column: i } = z.getSelectedView(), a = z.getCellContent(n, r, i), { width: o, height: s } = an(z, n, r, i);\n\t\t\t\t\tB.setEditingCell({\n\t\t\t\t\t\tsheet: n,\n\t\t\t\t\t\trow: r,\n\t\t\t\t\t\tcolumn: i,\n\t\t\t\t\t\ttext: a,\n\t\t\t\t\t\tcursorStart: a.length,\n\t\t\t\t\t\tcursorEnd: a.length,\n\t\t\t\t\t\tfocus: "cell",\n\t\t\t\t\t\treferencedRange: null,\n\t\t\t\t\t\t',
    model: "z",
    text: "a",
  },
  {
    what: "starts editing the selected cell from the formula bar",
    before:
      'onPointerDown: (t) => {\n\t\t\t\t\t\tif (!e.canEdit) return;\n\t\t\t\t\t\tlet [i, a, s] = r.getSelectedCell(), { width: c, height: l } = an(r, i, a, s);\n\t\t\t\t\t\to.setEditingCell({\n\t\t\t\t\t\t\tsheet: i,\n\t\t\t\t\t\t\trow: a,\n\t\t\t\t\t\t\tcolumn: s,\n\t\t\t\t\t\t\ttext: n,\n\t\t\t\t\t\t\treferencedRange: null,\n\t\t\t\t\t\t\tcursorStart: n.length,\n\t\t\t\t\t\t\tcursorEnd: n.length,\n\t\t\t\t\t\t\tfocus: "formula-bar",\n\t\t\t\t\t\t\t',
    model: "r",
    text: "n",
    after: ['\n\t\t\t\t\t\t\tmode: "edit",\n\t\t\t\t\t\t\teditorWidth: c,\n\t\t\t\t\t\t\teditorHeight: l\n\t\t\t\t\t\t}), t.stopPropagation();', '\n\t\t\t\t\t\t\tmode: "edit",\n\t\t\t\t\t\t\teditorWidth: c,\n\t\t\t\t\t\t\teditorHeight: l\n\t\t\t\t\t\t}), e.onTextUpdated(), t.stopPropagation();'],
  },
  {
    what: "hands the grid its model and canvas",
    kept: "this.model = e.model, this.sheetWidth = 0, this.sheetHeight = 0, this.canvas = e.elements.canvas,",
  },
  {
    what: "boxes the references it lists while a cell is edited",
    found: "drawActiveRanges(e, t) {\n\t\tlet n = this.workbookState.getActiveRanges(), r = this.ctx;",
    made: `drawActiveRanges(e, t) {\n\t\tlet n = this.canvas.closest("[${SELECTION_REFERENCES}]") ? ${REFERENCES}(this.model, this.model.getCellContent(...this.model.getSelectedCell())).activeRanges : this.workbookState.getActiveRanges(), r = this.ctx;`,
  },
]

/** What `edit` finds in the pinned entry, and what it leaves there. */
function spelled(edit: Edit): readonly [string, string] {
  if ("kept" in edit) return [edit.kept, edit.kept]
  if ("found" in edit) return [edit.found, edit.made]
  const [after, redrawn] = edit.after ?? ["", ""]
  return [edit.before + EMPTY_RANGES + after, `${edit.before}activeRanges: ${REFERENCES}(${edit.model}, ${edit.text}).activeRanges,${redrawn}`]
}

type Bundle = Record<string, { type: "chunk"; moduleIds: readonly string[] } | { type: "asset" }>

/** The plugin that has the pinned IronCalc color a formula's references and box them on the grid as
 * soon as its cell is entered for editing, with F2, a double-click or a click in the formula bar, as
 * the first keystroke does. The formula bar redraws the grid then, as F2 and a double-click do. Inside
 * an element with `SELECTION_REFERENCES`, where no cell is edited, the grid boxes the references of
 * the selected cell's formula instead. A `required` one fails the build whose bundle took no entry it
 * edited. */
export function ironcalcEditStart({ required = false } = {}) {
  const edited = new Set<string>()
  return {
    name: "ironcalc-edit-start",
    transform(code: string, id: string) {
      if (!PACKAGE_ENTRY.test(id.split("?", 1)[0])) return null
      edited.add(id)
      return editStart(code)
    },
    generateBundle(this: { error: (message: string) => void }, _: unknown, bundle: Bundle) {
      if (!required) return
      const bundled = Object.values(bundle).flatMap((output) => (output.type === "chunk" ? output.moduleIds : []))
      if (!bundled.some((id) => edited.has(id))) this.error(NEVER_EDITED)
    },
  }
}

/** The pinned IronCalc entry `code`, with every edit made. Throws when an edit does not find exactly
 * one place to make it, as in another version. */
export function editStart(code: string): string {
  return EDITS.reduce((current, edit) => {
    const [found, replaced] = spelled(edit)
    const at = current.indexOf(found)
    if (at < 0 || current.indexOf(found, at + 1) >= 0) throw new Error(`The pinned IronCalc no longer ${edit.what} where the edit-start edit expects`)
    return current.slice(0, at) + replaced + current.slice(at + found.length)
  }, code)
}
