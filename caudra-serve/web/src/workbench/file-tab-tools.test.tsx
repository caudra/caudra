import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"

import { tabId, worktreeKey } from "@/center/model"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "./editors"
import { documentMedia, FileTabTools, FIND, HEX, PREVIEW, SAVE, SOURCE } from "./file-tab-tools"
import type { Document } from "@/workbench/model"
import { mountInApp, unmountAll } from "./source-control/testing"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const CODE = "a.ts"
const NOTES = "notes.md"
const IMAGE = "picture.png"
const BLOB = "data.bin"
const SAVED = "saved"
const NODE = nodeIdSchema.parse("a".repeat(43))
const INSTANCE = "first-instance"
const document = (path: string, draft: string): Document => ({ path, snapshot: { kind: "text", contents: SAVED, hash: "h" }, draft, revision: 0, saving: false, issue: null, error: null })
const binary = (path: string, contentType: string): Document => ({ path, snapshot: { kind: "binary", bytes: 4, contentType, hash: "h" }, draft: "", revision: 0, saving: false, issue: null, error: null })

afterEach(() => {
  unmountAll()
  retractWorkbench(KEY)
})

async function mount(path: string, draft: string, shown = document(path, draft)) {
  const save = mock(async (_path: string, _overwrite?: boolean) => undefined)
  const workbench = { documents: { [path]: shown }, includeIgnored: false, save }
  publishWorkbench(KEY, { worktree: { id: WORKTREE.worktree, root: "/repo", node: SELF_NODE }, client: { worktreeId: WORKTREE.worktree }, workbench } as unknown as HostedWorkbench)
  const id = tabId({ kind: "file", ...WORKTREE, path })
  const { store } = await mountInApp(<FileTabTools id={id} />, store => store.getState().openFile(WORKTREE, path))
  return { store, save, id }
}

const buttons = () => [...globalThis.document.querySelectorAll('button:not([aria-label^="Problems,"]):not([aria-label="Code intelligence details"])')].map(button => button.textContent)
const button = (label: string) => [...globalThis.document.querySelectorAll("button")].find(button => button.textContent === label)!

test("document media retains the workbench client's routing target", () => {
  const client = { worktreeId: WORKTREE.worktree, node: NODE, instance: INSTANCE }
  expect(documentMedia(IMAGE, binary(IMAGE, "image/png"), client, true)).toMatchObject({
    kind: "image", source: { type: "file", path: IMAGE, worktreeId: client.worktreeId, node: NODE, instance: INSTANCE, includeIgnored: true }
  })
})

test.each([[SAVED, [FIND]], ["edited", [FIND, SAVE]]])("a file with draft %p shows %p", async (draft, shown) => {
  await mount(CODE, draft)

  expect(buttons()).toEqual(shown)
})

test("Find asks the editor to open its find panel each time", async () => {
  const { store, id } = await mount(CODE, SAVED)

  await act(async () => button(FIND).click())
  await act(async () => button(FIND).click())

  expect(store.getState().find[id]).toBe(2)
})

test("Save saves the draft and keeps the preview tab open", async () => {
  const { store, save, id } = await mount(CODE, "edited")
  expect(store.getState().center.groups.main!.preview).toBe(id)

  await act(async () => button(SAVE).click())

  expect(save.mock.calls).toEqual([[CODE, false]])
  expect(store.getState().center.groups.main!.preview).not.toBe(id)
})

test("Source opens the editor over a preview, and Preview returns to it", async () => {
  const { store, id } = await mount(NOTES, SAVED)
  expect(buttons()).toEqual([SOURCE])

  await act(async () => button(SOURCE).click())
  expect(store.getState().sourceOpen[id]).toBe(true)
  expect(buttons()).toEqual([FIND, PREVIEW])

  await act(async () => button(PREVIEW).click())
  expect(store.getState().sourceOpen[id]).toBe(false)
})

test("Hex shows a binary file's bytes over its preview, and Preview returns to it", async () => {
  const { store, id } = await mount(IMAGE, "", binary(IMAGE, "image/png"))
  expect(buttons()).toEqual([HEX])

  await act(async () => button(HEX).click())
  expect(store.getState().sourceOpen[id]).toBe(true)
  expect(buttons()).toEqual([PREVIEW])
})

test("a binary file without a preview has no tools", async () => {
  await mount(BLOB, "", binary(BLOB, "application/octet-stream"))

  expect(buttons()).toEqual([])
})
