import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import { editStart, ironcalcEditStart, NEVER_EDITED, REFERENCES, SELECTION_REFERENCES } from "./ironcalc-edit-start"

const ENTRY = resolve(import.meta.dirname, "../node_modules/@ironcalc/workbook/dist/ironcalc.js")
/** Where a later version might put the entry, which the edit does not recognise. */
const MOVED_ENTRY = ENTRY.replace(/\.js$/, ".mjs")
const EMPTY_RANGES = "activeRanges: [],"
/** How the pinned entry declares the function that reads a formula's references. */
const DECLARED = `function ${REFERENCES}(e, t, n) {`
/** Each entry point to editing, and the model and the text it hands the reference reader. */
const ENTRY_POINTS = ["t, a", "z, a", "r, n"]
/** The places the edited entry still starts an edit with an empty reference list: a key typed into a
 * selected cell, whose text is that key alone. */
const LEFT_EMPTY = 1
/** How the formula bar redraws the grid once it starts the edit, as F2 and a double-click do. */
const REDRAWN = "}), e.onTextUpdated(), t.stopPropagation();"
/** Where the grid reads the references it boxes. */
const DRAWN_RANGES = "let n = this.workbookState.getActiveRanges(), r = this.ctx;"

const entry = () => readFileSync(ENTRY, "utf8")
const count = (code: string, found: string) => code.split(found).length - 1

test("the pinned IronCalc fills the reference list at every entry point to editing, from the reader the keystroke uses", () => {
  const code = entry()
  expect(count(code, DECLARED), "the reader is the function the edit names").toBe(1)
  const edited = editStart(code)
  for (const handed of ENTRY_POINTS) expect(count(edited, `activeRanges: ${REFERENCES}(${handed}).activeRanges,`), handed).toBe(1)
  expect(count(edited, EMPTY_RANGES)).toBe(LEFT_EMPTY)
  expect(count(edited, REDRAWN)).toBe(1)
})

test("the grid boxes the selected cell's references inside the read-only attribute, and the edited cell's elsewhere", () => {
  const edited = editStart(entry())
  expect(count(edited, DRAWN_RANGES)).toBe(0)
  expect(count(edited, `this.canvas.closest("[${SELECTION_REFERENCES}]") ? ${REFERENCES}(this.model, this.model.getCellContent(...this.model.getSelectedCell())).activeRanges : this.workbookState.getActiveRanges()`)).toBe(1)
})

test.each([
  ["F2", "onCellEditStart: () => {"],
  ["double-click", "onDoubleClick: (t) => {\n\t\t\t\t\tif (!ue) return;"],
  ["formula bar", "if (!e.canEdit) return;\n\t\t\t\t\t\tlet [i, a, s] = r.getSelectedCell()"],
  ["keystroke", "o.setEditingCell(t), o.setActiveRanges(a.activeRanges)"],
  ["formula bar props", "onTextUpdated: a, workbookState: o } = e,"],
  ["grid's reference boxes", DRAWN_RANGES],
  ["grid's model and canvas", "this.canvas = e.elements.canvas,"],
])("an IronCalc that moved its %s code fails the edit", (_, code) => {
  expect(() => editStart(entry().replace(code, ""))).toThrow("IronCalc no longer")
})

test("an IronCalc whose reader is named otherwise fails the edit", () => {
  expect(() => editStart(entry().replaceAll(`${REFERENCES}(`, "Renamed("))).toThrow("IronCalc no longer")
})

/** What the plugin, `required` or not, says of a bundle of `bundled`, of which it transformed `transformed`. */
function bundleErrors(required: boolean, transformed: readonly string[], bundled: readonly string[]): string[] {
  const plugin = ironcalcEditStart({ required })
  for (const id of transformed) plugin.transform(entry(), id)
  const errors: string[] = []
  plugin.generateBundle.call({ error: (message: string) => void errors.push(message) }, {}, { "index.js": { type: "chunk", moduleIds: bundled } })
  return errors
}

test.each<[string, string[], string[], boolean, string | null]>([
  ["a build that edited the entry", [ENTRY], [ENTRY], true, null],
  ["a build whose bundle took no entry it recognised", [MOVED_ENTRY], [MOVED_ENTRY], true, NEVER_EDITED],
  ["a build whose bundle left out the entry it edited", [ENTRY], [], true, NEVER_EDITED],
  ["the dev server's prebundle, which may take the entry later", [], [], false, null],
])("%s passes or fails as it should", (_, transformed, bundled, required, failure) => {
  expect(bundleErrors(required, transformed, bundled)).toEqual(failure === null ? [] : [failure])
})

test.each([
  [`${ENTRY}?v=1a2b`, true],
  [MOVED_ENTRY, false],
])("the plugin edits %s: %p", (id, made) => {
  expect(ironcalcEditStart().transform(entry(), id) !== null).toBe(made)
})
