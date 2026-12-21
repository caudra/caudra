import { afterEach, expect, jest, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act, Activity, useState, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { EditorView, runScopeHandlers } from "@codemirror/view"
import { getIndentUnit, indentString } from "@codemirror/language"

import { WorkbenchError, type workbenchClient } from "@/workbench/client"
import { language } from "#web/workbench/language"
import { OCCURRENCE_CLASS } from "#web/workbench/occurrences"
import { wrapIndentClass } from "#web/workbench/word-wrap"
import { WORD_WRAP_KEY } from "#web/workbench/word-wrap-setting"
import type { FileDiff } from "@/workbench/schema"
import { EDIT, FOLDS, MOVES, type Fixture } from "./fixtures"
import { painted } from "./editor"
import { PREVIEW_DELAY, useLiveStructure } from "./live"
import type { DiffStructure, HunkRef } from "./model"
import { EVEN_SHARE, SIDES_KEY, sidesShare, WHOLE } from "./split-setting"
import DiffView, { RESIZE_SIDES, UPDATING, type DiffViewProps } from "./view"

const PATH = "lib.rs"
const OTHER_PATH = "main.rs"
const STALE = "stale reply"
const FRESH = "fresh reply"
const HUNK_ACTION = "Stage hunk"
const STYLES = new URL("./diff.css", import.meta.url)
const RULE = /([^{}]+)\{([^{}]*)\}/g
const BACKGROUND = /background:([^;]*)/
const SEE_THROUGH = /transparent|none/
const KEPT_SHARE = 30
const WIDGET_TEXT = "Review this line"
const REPLY_TEXT = "Half-typed reply"
const WIDE_CONTENT_PX = 800
const HANG_PREFIX = "cm-wrap-indent-"
const CALL_HANG = wrapIndentClass(4)

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  localStorage.removeItem(SIDES_KEY)
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(node: ReactNode) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(node))
  return { container, render: (next: ReactNode) => act(async () => root.render(next)) }
}

const view = (fixture: Fixture, props: Partial<DiffViewProps> = {}) =>
  mount(<DiffView path={PATH} old={fixture.old} next={fixture.next} structure={fixture.structure} {...props} />)

function editorOf(container: HTMLElement, label: string) {
  const content = container.querySelector<HTMLElement>(`[aria-label="${label}"]`)
  return content ? EditorView.findFromDOM(content) : null
}

const selectedLine = (editor: EditorView | null) => editor ? editor.state.doc.lineAt(editor.state.selection.main.head).number : null

test("split shows both sides with gaps where the other side has more rows", async () => {
  const { container } = await view(MOVES, { split: true })
  expect(container.querySelector("[data-layout]")?.getAttribute("data-layout")).toBe("split")
  expect(container.querySelectorAll(".cm-editor")).toHaveLength(2)
  const [before, after] = container.querySelectorAll(".dv-side")
  expect(before.querySelector(".dv-gap")?.getAttribute("style")).toContain("--dv-rows: 4")
  expect(before.querySelector(".dv-hunk")!.compareDocumentPosition(before.querySelector(".dv-gap")!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  expect(after.querySelector(".dv-gap")?.getAttribute("style")).toContain("--dv-rows: 4")
  expect(container.querySelectorAll(".dv-hunk")).toHaveLength(2)
  expect(after.querySelectorAll(".dv-line-moved")).toHaveLength(3)
})

test("unified shows the old lines above the new ones that replaced them, with their old numbers", async () => {
  const { container } = await view(MOVES)
  expect(container.querySelector("[data-layout]")?.getAttribute("data-layout")).toBe("unified")
  expect([...container.querySelectorAll("[data-old-line]")].map(line => line.getAttribute("data-old-line"))).toEqual(["6", "7", "8", "9"])
  expect(container.querySelector(".dv-old-numbers")?.textContent).toContain("6789")
})

test.each<[string, boolean]>([
  ["split", true],
  ["unified", false],
])("changed spans are painted on both sides: %s", async (_, split) => {
  const { container } = await view(EDIT, { split })
  expect([...container.querySelectorAll(".dv-mark-changed")].map(mark => mark.textContent)).toEqual(["1", "2"])
})

test("a move link scrolls the other side to where the code went", async () => {
  const { container } = await view(MOVES, { split: true })
  const link = [...container.querySelectorAll<HTMLButtonElement>(".dv-move-link")].find(button => button.textContent === "Moved from L7")
  expect(link === undefined).toBe(false)
  await act(async () => link!.click())
  expect(selectedLine(editorOf(container, `Before ${PATH}`))).toBe(7)
})

test("a moved block's old lines in the unified view link to its new place", async () => {
  const { container } = await view(MOVES)
  const link = [...container.querySelectorAll<HTMLButtonElement>(".dv-move-link")].find(button => button.textContent === "Moved to L1")
  await act(async () => link!.click())
  expect(selectedLine(editorOf(container, `After ${PATH}`))).toBe(1)
})

test("a folded run expands on click", async () => {
  const { container } = await view(FOLDS)
  const fold = container.querySelector<HTMLButtonElement>(".dv-fold")
  expect(fold?.textContent).toBe("6 lines reformatted")
  await act(async () => fold!.click())
  expect(container.querySelector(".dv-fold")).toBeNull()
  expect(container.querySelectorAll(".dv-line-reindented")).toHaveLength(6)
})

test.each([false, true])("find opens folds, steps, closes and returns focus (split=%s)", async split => {
  const { container } = await view(FOLDS, { split })
  const editor = editorOf(container, `After ${PATH}`)!
  editor.focus()
  const escaped = mock(() => {})
  window.addEventListener("keydown", escaped)
  const key = (target: HTMLElement, key: string, options: KeyboardEventInit = {}) => act(async () => {
    target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...options }))
  })
  try {
    await key(editor.contentDOM, "f", { ctrlKey: true })
    expect(escaped).not.toHaveBeenCalled()
    const input = container.querySelector<HTMLInputElement>('input[aria-label="Find in diff"]')!
    expect(document.activeElement).toBe(input)
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "value_")
      input.dispatchEvent(new Event("input", { bubbles: true }))
    })
    expect(container.querySelector(".dv-fold")).toBeNull()
    expect(container.querySelectorAll(".dv-find-match")).toHaveLength(split ? 12 : 6)
    expect(container.querySelector(".dv-find-current")?.textContent).toBe("value_")
    expect(container.querySelector('[role="search"] [role="status"]')?.textContent).toBe(split ? "1 of 12" : "1 of 6")
    await key(input, "Enter")
    expect(container.querySelector('[role="search"] [role="status"]')?.textContent).toBe(split ? "2 of 12" : "2 of 6")
    await key(input, "F3", { shiftKey: true })
    await key(input, "Enter", { shiftKey: true })
    expect(container.querySelector('[role="search"] [role="status"]')?.textContent).toBe(split ? "12 of 12" : "6 of 6")
    await key(input, "Escape")
    expect(container.querySelector('[role="search"]')).toBeNull()
    expect(container.querySelectorAll(".dv-find-match")).toHaveLength(0)
    expect(document.activeElement).toBe(editor.contentDOM)
  } finally { window.removeEventListener("keydown", escaped) }
})

test("compact diffs do not offer find", async () => {
  const { container } = await view(EDIT, { compact: true })
  expect(container.querySelector('[aria-label="Find in diff"]')).toBeNull()
  const editor = editorOf(container, `After ${PATH}`)!
  await act(async () => editor.contentDOM.dispatchEvent(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true })))
  expect(container.querySelector('[role="search"]')).toBeNull()
})

test("closing find after switching layouts focuses the replacement editor", async () => {
  const { container, render } = await view(EDIT, { split: true })
  const before = editorOf(container, `Before ${PATH}`)!
  before.focus()
  await act(async () => before.contentDOM.dispatchEvent(new KeyboardEvent("keydown", { key: "f", ctrlKey: true, bubbles: true })))
  await render(<DiffView path={PATH} old={EDIT.old} next={EDIT.next} structure={EDIT.structure} />)
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Close find"]')!.click())
  expect(document.activeElement).toBe(editorOf(container, `After ${PATH}`)!.contentDOM)
})

test("next and previous change step through the runs of changed rows", async () => {
  const { container } = await view(MOVES)
  const button = (label: string) => container.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)!
  await act(async () => button("Next change").click())
  await act(async () => button("Next change").click())
  expect(container.textContent).toContain("Change 2 of 2")
  expect(selectedLine(editorOf(container, `After ${PATH}`))).toBe(9)
  expect(button("Next change").disabled).toBe(true)
  await act(async () => button("Previous change").click())
  expect(container.textContent).toContain("Change 1 of 2")
})

test("each hunk header holds the actions its caller draws", async () => {
  const actions = mock((_hunk: HunkRef) => <button>{HUNK_ACTION}</button>)
  const { container } = await view(EDIT, { split: true, hunkActions: actions })
  const headers = container.querySelectorAll(".dv-hunk")
  expect(headers[0].textContent).not.toContain(HUNK_ACTION)
  expect(headers[1].querySelector(".dv-hunk-actions")?.textContent).toBe(HUNK_ACTION)
  expect(actions.mock.calls[0][0]).toEqual({ index: 0, kind: "Edited", scope: undefined, old: { start: 1, end: 4 }, new: { start: 1, end: 4 } })
})

test("a word clicked on one side of a split diff highlights on both", async () => {
  const { container } = await view(EDIT, { split: true })
  const after = editorOf(container, `After ${PATH}`)!
  const at = after.state.doc.toString().indexOf("total") + 1
  await act(async () => after.dispatch({ selection: { anchor: at }, userEvent: "select.pointer" }))
  for (const side of container.querySelectorAll(".dv-side")) expect([...side.querySelectorAll(`.${OCCURRENCE_CLASS}`)].map(mark => mark.textContent)).toEqual(["total"])
})

test("a diff without a structure compares the texts here", async () => {
  const { container } = await mount(<DiffView path="notes.txt" old={"a\nlet b = 1\n"} next={"a\nlet b = 2\n"} />)
  expect([...container.querySelectorAll(".dv-mark-changed")].map(mark => mark.textContent)).toEqual(["1", "2"])
})

const CALL: Fixture = {
  old: "fn main() {\n    let total = (\"b\", 2, false);\n}\n",
  next: "fn main() {\n    let total = (\"a\", 1, true);\n}\n",
  structure: { ...EDIT.structure, hunks: [{ ...EDIT.structure.hunks[0], rows: [["=", 1, 1], ["-", 2, [[18, 30, "c"]]], ["+", 2, [[18, 29, "c"]]], ["=", 3, 3]] }] },
}

test.each<[string, boolean]>([
  ["split", true],
  ["unified", false],
])("a changed span that starts inside one syntax token and covers others is one element: %s", async (_, split) => {
  const { container } = await view(CALL, { split })
  await act(async () => { await language(PATH) })
  const marks = [...container.querySelectorAll(".dv-mark-changed")]
  expect(marks.map(mark => mark.textContent)).toEqual(['b", 2, false', 'a", 1, true'])
  for (const mark of marks) expect(mark.querySelectorAll("span").length).toBeGreaterThanOrEqual(3)
})

test.each<[string, string[]]>([
  ["on", [CALL_HANG]],
  ["off", []],
])("a removed line in the unified view hangs its wrapped rows under its indent only while lines wrap: %s", async (setting, hangs) => {
  const clientWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth")!
  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get: () => WIDE_CONTENT_PX })
  localStorage.setItem(WORD_WRAP_KEY, setting)
  try {
    const { container } = await view(CALL)
    const removed = [...container.querySelectorAll("[data-old-line]")]
    expect(removed.flatMap(line => [...line.classList].filter(name => name.startsWith(HANG_PREFIX)))).toEqual(hangs)
  } finally {
    Object.defineProperty(HTMLElement.prototype, "clientWidth", clientWidth)
    localStorage.removeItem(WORD_WRAP_KEY)
  }
})

test("a diff whose lines do not wrap paints without reading how wide its editors are", async () => {
  const clientWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth")!
  const read: Element[] = []
  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get(this: HTMLElement) { read.push(this); return clientWidth.get!.call(this) } })
  localStorage.setItem(WORD_WRAP_KEY, "off")
  try {
    await view(MOVES, { split: true })
    expect(read.filter(element => element.classList.contains("cm-content"))).toEqual([])
  } finally {
    Object.defineProperty(HTMLElement.prototype, "clientWidth", clientWidth)
    localStorage.removeItem(WORD_WRAP_KEY)
  }
})

const MOD = /Mac/.test(navigator.platform) ? { metaKey: true } : { ctrlKey: true }
const press = (editor: EditorView, key: string, modifiers: KeyboardEventInit = {}) =>
  act(async () => { runScopeHandlers(editor, new KeyboardEvent("keydown", { key, ...modifiers }), "editor") })

test("the editable side indents a new line and toggles line comments by key", async () => {
  const { container } = await view(CALL, { onChange: () => undefined })
  await act(async () => { await language(PATH) })
  const editor = editorOf(container, `After ${PATH}`)!
  await act(async () => { editor.dispatch({ selection: { anchor: editor.state.doc.line(1).to } }) })
  await press(editor, "Enter")
  expect(editor.state.doc.line(2).text).toBe(indentString(editor.state, getIndentUnit(editor.state)))
  await act(async () => { editor.dispatch({ selection: { anchor: editor.state.doc.line(3).from } }) })
  await press(editor, "/", MOD)
  expect(editor.state.doc.line(3).text).toBe('    // let total = ("a", 1, true);')
})

type Client = ReturnType<typeof workbenchClient>
const BASE: FileDiff = { path: PATH, old: EDIT.old, new: EDIT.next, binary: false, structure: EDIT.structure }

function Live({ client, text }: { client: Client; text: string }) {
  const live = useLiveStructure(client, { path: PATH, target: "working" }, BASE, text)
  return live.structure && <>
    {live.error && <p role="alert">{live.error}</p>}
    <DiffView path={PATH} old={BASE.old} next={text} structure={live.structure} updating={live.updating} onChange={() => undefined} />
  </>
}

test("edits ask the server again once they rest, and a reply for an older draft is dropped", async () => {
  jest.useFakeTimers()
  const replies: ((structure: DiffStructure) => void)[] = []
  const previewDiff = mock((_query: object) => new Promise<DiffStructure>(resolve => replies.push(resolve)))
  const client = { previewDiff } as unknown as Client
  const { container, render } = await mount(<Live client={client} text={EDIT.next} />)
  await act(async () => jest.advanceTimersByTime(PREVIEW_DELAY))
  expect(previewDiff).not.toHaveBeenCalled()
  await render(<Live client={client} text={`${EDIT.next}first\n`} />)
  await act(async () => jest.advanceTimersByTime(PREVIEW_DELAY))
  await render(<Live client={client} text={`${EDIT.next}second\n`} />)
  await act(async () => jest.advanceTimersByTime(PREVIEW_DELAY))
  expect(previewDiff.mock.calls.map(([query]) => query)).toEqual([
    { path: PATH, target: "working", text: `${EDIT.next}first\n` },
    { path: PATH, target: "working", text: `${EDIT.next}second\n` },
  ])
  await act(async () => replies[1]({ ...EDIT.structure, badge: FRESH }))
  await act(async () => replies[0]({ ...EDIT.structure, badge: STALE }))
  expect(container.textContent).toContain(FRESH)
  expect(container.textContent).not.toContain(STALE)
})

test("a refused preview asks again after the delay", async () => {
  jest.useFakeTimers()
  const previewDiff = mock((_query: object) => previewDiff.mock.calls.length === 1
    ? Promise.reject(new WorkbenchError(429, "busy"))
    : Promise.resolve({ ...EDIT.structure, badge: FRESH }))
  const client = { previewDiff } as unknown as Client
  const { container } = await mount(<Live client={client} text={`${EDIT.next}typed\n`} />)
  await act(async () => jest.advanceTimersByTime(PREVIEW_DELAY))
  expect(previewDiff).toHaveBeenCalledTimes(1)
  await act(async () => jest.advanceTimersByTime(PREVIEW_DELAY))
  expect(previewDiff).toHaveBeenCalledTimes(2)
  expect(container.textContent).toContain(FRESH)
  expect(container.querySelector('[role="alert"]')).toBeNull()
})

test("the toolbar says the diff is updating only while the server compares a draft", async () => {
  jest.useFakeTimers()
  const replies: ((structure: DiffStructure) => void)[] = []
  const client = { previewDiff: (_query: object) => new Promise<DiffStructure>(resolve => replies.push(resolve)) } as unknown as Client
  const { container } = await mount(<Live client={client} text={`${EDIT.next}typed\n`} />)
  const updating = () => [...container.querySelectorAll('[role="status"]')].find(status => status.textContent === UPDATING)!
  expect(updating().classList.contains("invisible")).toBe(true)
  await act(async () => jest.advanceTimersByTime(PREVIEW_DELAY))
  expect(updating().classList.contains("invisible")).toBe(false)
  await act(async () => replies[0](EDIT.structure))
  expect(updating().classList.contains("invisible")).toBe(true)
})

test("a diff compared line by line says why", async () => {
  const { container } = await view({ ...EDIT, structure: { ...EDIT.structure, engine: "line:diff_deadline" } }, { compact: true })
  expect(container.querySelector('[role="note"]')?.textContent).toBe("Compared line by line: the comparison took too long.")
})

test("changed lines tint without hiding the selection CodeMirror draws beneath them", () => {
  const tints = [...readFileSync(STYLES, "utf8").matchAll(RULE)]
    .filter(([, selector, body]) => /\.dv-line-(added|removed|moved|reindented)\b/.test(selector) && BACKGROUND.test(body))
    .map(([, , body]) => BACKGROUND.exec(body)![1])
  expect(tints.length).toBeGreaterThan(0)
  for (const tint of tints) expect(tint).toMatch(SEE_THROUGH)
})

test("split sides open at the share the last drag of their handle kept", async () => {
  localStorage.setItem(SIDES_KEY, String(KEPT_SHARE))
  const { container } = await view(EDIT, { split: true })
  expect(container.querySelector('[role="separator"]')?.getAttribute("aria-label")).toBe(RESIZE_SIDES)
  const shares = [...container.querySelectorAll<HTMLElement>("[data-panel]")].map(panel => Number(panel.style.flexGrow))
  expect(shares).toEqual([KEPT_SHARE, WHOLE - KEPT_SHARE])
})

test.each([["unset", null], ["not a number", "wide"], ["nothing", "0"], ["everything", "100"]])("a kept share of %s opens even", (_, kept) => {
  if (kept !== null) localStorage.setItem(SIDES_KEY, kept)
  expect(sidesShare()).toBe(EVEN_SHARE)
})

test.each([false, true])("new and old line widgets sit after their exact lines, split=%p", async split => {
  const { container } = await view(EDIT, { split, lineWidgets: [
    { key: "before", side: "old", line: 2, render: () => <p>{WIDGET_TEXT}</p> },
    { key: "after", side: "new", line: 2, render: () => <p>{WIDGET_TEXT}</p> },
  ] })
  const before = container.querySelector('[data-line-widget="before"]')!
  const after = container.querySelector('[data-line-widget="after"]')!
  expect(before.previousElementSibling?.textContent).toContain("let total = 1;")
  expect(after.previousElementSibling?.textContent).toContain("let total = 2;")
  if (split) expect(before.closest(".dv-side")).not.toBe(after.closest(".dv-side"))
  else expect(before.previousElementSibling?.getAttribute("data-old-line")).toBe("2")
})

test("old context maps to its new line in the unified editor", async () => {
  const { container } = await mount(<DiffView path={PATH} old={"a\nb\nc\n"} next={"inserted\na\nb\nc\n"} lineWidgets={[{ key: "context", side: "old", line: 2, render: () => WIDGET_TEXT }]} />)
  const slot = container.querySelector('[data-line-widget="context"]')!
  expect(slot.previousElementSibling?.textContent).toBe("b")
  expect(slot.nextElementSibling?.textContent).toBe("c")
  expect(slot.closest(".dv-deleted")).toBeNull()
})

test.each([false, true])("a widget expands a fold hiding its line, split=%p", async split => {
  const { container } = await view(FOLDS, { split, lineWidgets: [{ key: "folded", side: "old", line: 4, render: () => WIDGET_TEXT }] })
  expect(container.querySelector(".dv-fold")).toBeNull()
  expect(container.querySelector('[data-line-widget="folded"]')?.previousElementSibling?.textContent).toContain("value_2")
})

function ReplyDraft() {
  const [text, setText] = useState("")
  return <input aria-label="Inline reply" value={text} onChange={event => setText(event.target.value)} />
}

test("deleted widgets keep their React state across redraws, scrolling, and editor recreation", async () => {
  const widgets = [{ key: "reply", side: "old" as const, line: 2, render: () => <ReplyDraft /> }]
  const props = { path: PATH, old: EDIT.old, next: EDIT.next, structure: EDIT.structure, lineWidgets: widgets }
  const { container, render } = await mount(<DiffView {...props} />)
  const input = container.querySelector<HTMLInputElement>('[aria-label="Inline reply"]')!
  const slot = input.parentElement
  const deleted = slot?.parentElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, REPLY_TEXT)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await render(<DiffView {...props} structure={{ ...EDIT.structure }} />)
  expect(input.parentElement?.parentElement).not.toBe(deleted)
  expect(container.querySelector('[aria-label="Inline reply"]')).toBe(input)
  await act(async () => {
    const editor = editorOf(container, `After ${PATH}`)!
    editor.scrollDOM.dispatchEvent(new Event("scroll"))
    editor.dispatch({ effects: EditorView.scrollIntoView(editor.state.doc.length) })
  })
  await render(<DiffView {...props} split />)
  expect(container.querySelector('[aria-label="Inline reply"]')).toBe(input)
  expect(input.value).toBe(REPLY_TEXT)
  expect(input.parentElement).toBe(slot)
})

test.each([false, true])("gutter actions include deleted lines, keyboard access and shift-click, split=%p", async split => {
  const action = mock()
  const { container } = await view(EDIT, { split, onLineAction: action })
  const button = container.querySelector<HTMLButtonElement>('[aria-label="Comment on line 2 (old side)"]')!
  expect(button.tabIndex).toBe(0)
  expect(button.closest('[aria-hidden="true"]')).toBeNull()
  await act(async () => { button.focus(); button.dispatchEvent(new MouseEvent("click", { bubbles: true, shiftKey: true })) })
  expect(action.mock.calls).toEqual([["old", 2, true]])
  await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="Comment on line 3 (new side)"]')!.click() })
  expect(action.mock.calls.at(-1)).toEqual(["new", 3, false])
})

test("file line coordinates also work for excerpts and ignore lines outside them", async () => {
  const action = mock()
  const { container } = await view(EDIT, {
    excerpt: { old: [[1, 40]], new: [[1, 80]] }, onLineAction: action,
    lineWidgets: [{ key: "excerpt", side: "old", line: 41, render: () => WIDGET_TEXT }, { key: "outside", side: "new", line: 20, render: () => WIDGET_TEXT }],
  })
  expect(container.querySelector('[data-line-widget="excerpt"]')?.previousElementSibling?.getAttribute("data-old-line")).toBe("41")
  expect(container.querySelector('[data-line-widget="outside"]')).toBeNull()
  await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="Comment on line 81 (new side)"]')!.click() })
  expect(action.mock.calls).toEqual([["new", 81, false]])
})

test("omitting review props leaves the ordinary diff and hidden number gutters unchanged", async () => {
  const { container, render } = await view(EDIT)
  const content = container.querySelector(".cm-content")!.innerHTML
  const gutters = container.querySelector(".cm-gutters")!.innerHTML
  await render(<DiffView path={PATH} old={EDIT.old} next={EDIT.next} structure={EDIT.structure} lineWidgets={[]} />)
  expect(container.querySelector(".cm-content")!.innerHTML).toBe(content)
  expect(container.querySelector(".cm-gutters")!.innerHTML).toBe(gutters)
  expect(container.querySelector(".cm-gutters")?.getAttribute("aria-hidden")).toBe("true")
  expect(container.querySelector(".dv-comment-gutter, .dv-line-widget")).toBeNull()
})

test("without review props an edit only maps the last diff until a new structure arrives", async () => {
  const onChange = mock()
  const { container, render } = await view(EDIT, { onChange })
  const editor = editorOf(container, `After ${PATH}`)!
  await act(async () => { editor.dispatch({ changes: { from: 0, insert: "// draft\n" } }) })
  const mapped = editor.state.field(painted)
  await render(<DiffView path={PATH} old={EDIT.old} next={editor.state.sliceDoc()} structure={EDIT.structure} onChange={onChange} />)
  expect(editor.state.field(painted)).toBe(mapped)
})

test("hovering deleted DOM rows reveals their gutter action too", async () => {
  const { container } = await view(EDIT, { onLineAction: () => {} })
  await act(async () => { container.querySelector('[data-old-line="2"]')!.dispatchEvent(new MouseEvent("mousemove", { bubbles: true })) })
  expect(container.querySelector('.dv-line-hover')?.getAttribute("aria-label")).toBe("Comment on line 2 (old side)")
})

test.each<[string, boolean]>([
  ["split", true],
  ["unified", false],
])("a %s diff that Activity hides and shows again keeps its editors and what they painted", async (_, split) => {
  const shown = (mode: "visible" | "hidden") => <Activity mode={mode}><DiffView path={PATH} old={MOVES.old} next={MOVES.next} structure={MOVES.structure} split={split} /></Activity>
  const { container, render } = await mount(shown("visible"))
  const editor = editorOf(container, `After ${PATH}`)!
  const paint = editor.state.field(painted)
  await render(shown("hidden"))
  await render(shown("visible"))
  expect(editorOf(container, `After ${PATH}`)).toBe(editor)
  expect(editor.state.field(painted)).toBe(paint)
  expect(container.querySelectorAll(".cm-editor")).toHaveLength(split ? 2 : 1)
})

test("a skipped file ignores a late resize measure but keeps callbacks and measures when visible", async () => {
  const { container } = await view(MOVES, { fit: true })
  const editor = editorOf(container, `After ${PATH}`)!
  editor.dom.checkVisibility = options => !options?.contentVisibilityAuto
  const measure = jest.spyOn(EditorView.prototype, "requestMeasure")
  try {
    editor.requestMeasure()
    expect(measure).not.toHaveBeenCalled()
    const request = { read: () => editor.dom.clientWidth }
    editor.requestMeasure(request)
    expect(measure).toHaveBeenCalledWith(request)
    editor.dom.checkVisibility = () => true
    editor.requestMeasure()
    expect(measure).toHaveBeenCalledTimes(2)
  } finally {
    measure.mockRestore()
  }
})

test("a diff of another file builds new editors and destroys the old", async () => {
  const { container, render } = await view(MOVES)
  const editor = editorOf(container, `After ${PATH}`)!
  await render(<DiffView path={OTHER_PATH} old={MOVES.old} next={MOVES.next} structure={MOVES.structure} />)
  expect(editorOf(container, `After ${OTHER_PATH}`)).not.toBe(editor)
  expect(editor.dom.isConnected).toBe(false)
  expect(container.querySelectorAll(".cm-editor")).toHaveLength(1)
})
