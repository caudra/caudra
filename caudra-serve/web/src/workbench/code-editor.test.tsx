import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { EditorView } from "@codemirror/view"

import CodeEditor from "#web/workbench/code-editor"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PATH = "app.ts"
const LINES = ["export const a = 1", "export const b = 2", "export const c = 3"]
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test.each([
  ["\r\n", "\n"],
  ["\n", "\r\n"],
])("a value whose line breaks change from %j to %j keeps its lines", async (before, after) => {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const show = (value: string) => act(async () => root.render(<CodeEditor path={PATH} value={value} line={1} reveal={0} />))
  await show(LINES.join(before))

  await show(LINES.join(after))

  const view = EditorView.findFromDOM(document.querySelector<HTMLElement>(".cm-editor")!)!
  expect(Array.from({ length: view.state.doc.lines }, (_, index) => view.state.doc.line(index + 1).text)).toEqual(LINES)
  expect(view.state.sliceDoc()).toBe(LINES.join(after))
})
