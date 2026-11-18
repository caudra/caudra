import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { EditorView, runScopeHandlers } from "@codemirror/view"

import { EDIT, type Fixture } from "#web/diff/fixtures"
import { hunkLines } from "#web/diff/hunk"
import DiffView from "#web/diff/view"
import { undoHistory } from "@/lib/undo"
import { WorkbenchError, type workbenchClient } from "@/workbench/client"
import type { ActionDialog } from "./dialogs"
import { UNSAVED_HUNK, useHunkActions } from "./hunk-actions"
import type { HunkRequest } from "@/workbench/schema"

const PATH = "lib.rs"
const STALE = "The file changed after its diff was read. Reload the diff and try again"
const CONFLICT = 409
const REVERTED_HASH = "reverted"
const NEW_FILE: Fixture = {
  old: "",
  next: "one\ntwo\n",
  structure: { ...EDIT.structure, stat: { added: 2, removed: 0 }, hunks: [{ before_start: 0, after_start: 1, kind: "Edited", folds: [], rows: [["+", 1, []], ["+", 2, []]] }] },
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

type Harness = {
  target?: HunkRequest["target"]
  fixture?: Fixture
  shown?: boolean
  edited?: boolean
  hunk?: (request: HunkRequest) => Promise<void>
}

async function harness({ target = "working", fixture = EDIT, shown = true, edited = false, hunk = async () => undefined }: Harness = {}) {
  const client = {
    hunk: mock(hunk),
    read: mock(async () => ({ hash: REVERTED_HASH })),
    write: mock(async () => ({ hash: "" })),
  }
  const refresh = mock(async () => undefined)
  const report = mock((_error: string | null) => undefined)
  const confirm = mock((_dialog: ActionDialog) => undefined)
  function Diff() {
    const actions = useHunkActions({
      client: client as unknown as ReturnType<typeof workbenchClient>, path: PATH, target, edited, refresh, report, confirm,
      shown: shown ? { structure: fixture.structure, next: fixture.next } : null,
    })
    return <DiffView path={PATH} old={fixture.old} next={fixture.next} structure={fixture.structure} {...actions} />
  }
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(<Diff />))
  const button = (label: string) => container.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`)
  const click = (label: string) => act(async () => button(label)!.click())
  return { container, client, refresh, report, confirm, button, click }
}

const labels = (container: HTMLElement) => [...container.querySelectorAll(".dv-hunk-actions button")].map(button => button.getAttribute("aria-label"))

test.each<[string, HunkRequest["target"], boolean, string[]]>([
  ["working tree", "working", true, ["Stage hunk", "Revert hunk"]],
  ["staged", "staged", true, ["Unstage hunk"]],
  ["no structure to act on", "working", false, []],
])("buttons per target: %s", async (_name, target, shown, expected) => {
  const { container } = await harness({ target, shown })
  expect(labels(container)).toEqual(expected)
})

test("stage sends the hunk's lines and the hashes of the diff it was read from, then refreshes", async () => {
  const { client, refresh, click } = await harness()
  await click("Stage hunk")
  expect(client.hunk.mock.calls[0][0]).toEqual({
    path: PATH, from: null, target: "working", action: "stage", ...hunkLines(EDIT.structure, 0),
    old_hash: EDIT.structure.old_hash, new_hash: EDIT.structure.new_hash,
  })
  expect(refresh).toHaveBeenCalledTimes(1)
})

test("a stale diff shows the server's message and reads the diff again", async () => {
  const { report, refresh, click } = await harness({ hunk: async () => { throw new WorkbenchError(CONFLICT, STALE) } })
  await click("Stage hunk")
  expect(report.mock.calls.at(-1)?.[0]).toBe(STALE)
  expect(refresh).toHaveBeenCalledTimes(1)
})

test("revert offers an undo that writes back the replaced text while the file is still as the revert left it", async () => {
  const { client, refresh, click } = await harness()
  await click("Revert hunk")
  expect(client.hunk.mock.calls[0][0].action).toBe("revert")
  await act(async () => { await undoHistory.undo() })
  expect(client.write.mock.calls[0] as unknown[]).toEqual([PATH, EDIT.next, REVERTED_HASH])
  expect(refresh).toHaveBeenCalledTimes(2)
})

test("a revert that empties the file asks first", async () => {
  const { client, confirm, click } = await harness({ fixture: NEW_FILE })
  await click("Revert hunk")
  expect(client.hunk).not.toHaveBeenCalled()
  await act(async () => confirm.mock.calls[0][0].run("", ""))
  expect(client.hunk.mock.calls[0][0]).toMatchObject({ action: "revert", before: [0, 0], after: [1, 2] })
})

test("unsaved edits block hunk actions with a message", async () => {
  const { client, report, button, click } = await harness({ edited: true })
  expect(button("Stage hunk")?.getAttribute("aria-disabled")).toBe("true")
  await click("Stage hunk")
  expect(client.hunk).not.toHaveBeenCalled()
  expect(report.mock.calls.at(-1)?.[0]).toBe(UNSAVED_HUNK)
})

test("the keys act on the hunk at the cursor, and only the ones its target offers", async () => {
  const { container, client } = await harness({ target: "staged" })
  const content = container.querySelector<HTMLElement>(`[aria-label="After ${PATH}"]`)!
  const editor = EditorView.findFromDOM(content)!
  editor.dispatch({ selection: { anchor: editor.state.doc.line(2).from } })
  const press = (key: string, modifiers: KeyboardEventInit) => act(async () => { runScopeHandlers(editor, new KeyboardEvent("keydown", { key, ...modifiers }), "editor") })
  await press("k", { ctrlKey: true })
  await press("s", { ctrlKey: true, altKey: true })
  expect(client.hunk).not.toHaveBeenCalled()
  await press("k", { ctrlKey: true })
  await press("u", { ctrlKey: true, altKey: true })
  expect(client.hunk.mock.calls[0][0]).toMatchObject({ target: "staged", action: "unstage", before: [1, 3], after: [1, 3] })
})
