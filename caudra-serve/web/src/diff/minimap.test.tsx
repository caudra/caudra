import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { Text } from "@codemirror/state"
import { EditorView } from "@codemirror/view"

import { MINIMAP_KEY } from "#web/workbench/minimap-setting"
import { MINIMAP } from "#web/workbench/minimap-button"
import { EDIT, FOLDS, type Fixture } from "./fixtures"
import { strokes, type Stroke } from "./minimap"
import { diffModel } from "./model"
import DiffView from "./view"

const PATH = "lib.rs"
const NO_OFFSETS = { old: 0, new: 0 }
const MINIMAP_CLASS = ".cm-minimap"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  localStorage.removeItem(MINIMAP_KEY)
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(node: ReactNode) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(node))
  return container
}

function editorOf(container: HTMLElement, label: string) {
  const content = container.querySelector<HTMLElement>(`[aria-label="${label}"]`)
  return content ? EditorView.findFromDOM(content) : null
}

/** Every stroke of `fixture`'s diff, as its kind, column and text. */
async function drawn(fixture: Fixture, split: boolean) {
  const container = await mount(<DiffView path={PATH} old={fixture.old} next={fixture.next} structure={fixture.structure} split={split} />)
  const views = { old: editorOf(container, `Before ${PATH}`), new: editorOf(container, `After ${PATH}`) }
  const model = diffModel(fixture.structure, { old: fixture.old, new: fixture.next })
  const old = split ? null : { doc: Text.of(fixture.old.replace(/\n$/, "").split("\n")), syntax: null }
  const describe = ({ kind, column, line }: Stroke) => [kind, column, line ? line.doc.line(line.number).text : null]
  return strokes({ views, model, old }, NO_OFFSETS, 0, Number.POSITIVE_INFINITY).toSorted((a, b) => a.column - b.column || a.top - b.top).map(describe)
}

test("unified draws a hunk's header, then each removed line above the added line that replaced it", async () => {
  expect(await drawn(EDIT, false)).toEqual([
    ["separator", 0, null],
    [null, 0, "fn main() {"],
    ["removed", 0, "    let total = 1;"],
    ["added", 0, "    let total = 2;"],
    [null, 0, "}"],
  ])
})

test("split draws the old side in the left half and the new side in the right half", async () => {
  expect(await drawn(EDIT, true)).toEqual([
    ["separator", 0, null],
    [null, 0, "fn main() {"],
    ["removed", 0, "    let total = 1;"],
    [null, 0, "}"],
    ["separator", 40, null],
    [null, 40, "fn main() {"],
    ["added", 40, "    let total = 2;"],
    [null, 40, "}"],
  ])
})

test("a fold draws as one separator in place of the lines it hides", async () => {
  expect((await drawn(FOLDS, false)).map(([kind]) => kind)).toEqual(["separator", null, "added", "separator", "added", null])
})

test("a diff that grows with its rows has no minimap and no toggle", async () => {
  const container = await mount(<DiffView path={PATH} old={EDIT.old} next={EDIT.next} structure={EDIT.structure} fit />)
  expect(container.querySelector(MINIMAP_CLASS)).toBeNull()
  expect([...container.querySelectorAll("button")].some(button => button.textContent === MINIMAP)).toBe(false)
})

test("the Minimap button removes a scrolling diff's minimap and keeps the choice", async () => {
  const container = await mount(<DiffView path={PATH} old={EDIT.old} next={EDIT.next} structure={EDIT.structure} />)
  expect(container.querySelector(MINIMAP_CLASS)).not.toBeNull()
  const toggle = [...container.querySelectorAll("button")].find(button => button.textContent === MINIMAP)!
  expect(toggle.getAttribute("aria-pressed")).toBe("true")
  await act(async () => toggle.click())
  expect(container.querySelector(MINIMAP_CLASS)).toBeNull()
  expect(toggle.getAttribute("aria-pressed")).toBe("false")
  expect(localStorage.getItem(MINIMAP_KEY)).toBe("off")
})
