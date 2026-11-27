import { afterEach, expect, mock, test } from "bun:test"
import { syntaxTree } from "@codemirror/language"
import { EditorSelection } from "@codemirror/state"
import { EditorView, runScopeHandlers } from "@codemirror/view"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { collapseCursors, DESCRIPTION_LABEL, DescriptionEditor } from "./description-editor"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const BOLD = "**cookie**"
const PLAIN = "plain"
const ADDED = " more"
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function render(value: string, disabled = false, onChange = (_: string) => undefined) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const show = (value: string, disabled: boolean) => act(() => root.render(<DescriptionEditor value={value} disabled={disabled} onChange={onChange} />))
  show(value, disabled)
  return { show, view: () => EditorView.findFromDOM(document.querySelector<HTMLElement>(".cm-editor")!)! }
}

test("the_description_parses_as_markdown", () => {
  const { view } = render(BOLD)
  const names: string[] = []
  syntaxTree(view().state).iterate({ enter: node => { names.push(node.name) } })
  expect(names).toContain("StrongEmphasis")
  expect(view().contentDOM.getAttribute("aria-label")).toBe(DESCRIPTION_LABEL)
})

test("typing_reports_the_new_text", () => {
  const onChange = mock((_: string) => undefined)
  const { view } = render(PLAIN, false, onChange)
  act(() => view().dispatch({ changes: { from: PLAIN.length, insert: ADDED } }))
  expect(onChange).toHaveBeenLastCalledWith(PLAIN + ADDED)
})

test("a_new_value_replaces_the_text", () => {
  const { show, view } = render(PLAIN)
  show(BOLD, false)
  expect(view().state.sliceDoc()).toBe(BOLD)
})

test("mod_d_adds_a_cursor_at_the_next_occurrence", () => {
  const { view } = render(`${PLAIN} ${PLAIN}`)
  act(() => view().dispatch({ selection: EditorSelection.range(0, PLAIN.length) }))
  act(() => { runScopeHandlers(view(), new KeyboardEvent("keydown", { key: "d", ctrlKey: true }), "editor") })
  expect(view().state.selection.ranges.map(range => view().state.sliceDoc(range.from, range.to))).toEqual([PLAIN, PLAIN])
})

test("escape_leaves_one_cursor_before_it_closes_anything", () => {
  const { view } = render(PLAIN)
  act(() => view().dispatch({ selection: EditorSelection.create([EditorSelection.cursor(0), EditorSelection.cursor(PLAIN.length)]) }))
  expect(collapseCursors(view().contentDOM)).toBe(true)
  expect(view().state.selection.ranges).toHaveLength(1)
  expect(collapseCursors(view().contentDOM)).toBe(false)
})

test.each([true, false])("disabled_makes_it_read_only (%p)", disabled => {
  const { show, view } = render(PLAIN, !disabled)
  show(PLAIN, disabled)
  expect(view().state.readOnly).toBe(disabled)
})
