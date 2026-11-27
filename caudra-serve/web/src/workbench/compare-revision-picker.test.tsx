import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"

import { worktreeKey } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import type { AppStore } from "@/store"
import type { CompareItem } from "@/workbench/compare"
import type { CompareQuery, GitRefs } from "@/workbench/schema"
import CompareRevisionPicker, { COMPARE_WITH_REVISION } from "./compare-revision-picker"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "./editors"
import { mountInApp, unmountAll } from "./source-control/testing"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const TAG = "v1.2"
const FULL_TAG = `refs/tags/${TAG}`
const TAG_ID = "0123456789abcdef0123456789abcdef01234567"
const REFS: GitRefs = {
  branches: [{ name: "main", target: TAG_ID }], remotes: [], tags: [{ name: TAG, target: TAG_ID }],
  current: "main", upstream: null, remote_names: [], branch_states: { default: null, branches: [] }, fetched_at: null,
}
const FILE: CompareItem = { worktree: WORKTREE, path: "src/a.ts", kind: "file" }
const FOLDER: CompareItem = { worktree: WORKTREE, path: "src", kind: "folder" }

afterEach(() => { mock.restore(); unmountAll(); retractWorkbench(KEY) })

async function pick(target: CompareItem) {
  const client = {
    refs: mock(async () => REFS),
    compare: mock(async (_query: CompareQuery) => ({ base: { id: TAG_ID, name: TAG, kind: "tag" } })),
  }
  const workbench = { batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false } }
  publishWorkbench(KEY, { worktree: { id: "w1", root: "/repo" }, client, workbench } as unknown as HostedWorkbench)
  const { store } = await mountInApp(<CompareRevisionPicker target={target} />, app => app.getState().setComparingRevision(target))
  expect(document.querySelector('[role="dialog"]')!.textContent).toContain(COMPARE_WITH_REVISION)
  expect(document.querySelector('[role="option"]')?.textContent).not.toContain("Working tree")
  const option = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(element => element.textContent?.startsWith(TAG))!
  await act(async () => option.click())
  return { store, client }
}

const shownTab = (store: AppStore, kind: string) => Object.values(store.getState().center.tabs).find(tab => tab.kind === kind)

test("a file picked at a tag is resolved by the tag's full name to its commit and opens as the old side of its diff with the working tree, named by the tag", async () => {
  const { store, client } = await pick(FILE)

  expect(client.compare.mock.calls).toEqual([[{ base: FULL_TAG, head: FULL_TAG, direct: true }]])
  expect(shownTab(store, "diff")).toEqual({ kind: "diff", ...WORKTREE, path: FILE.path, target: "compare", base: TAG_ID, label: `a.ts (${TAG}) ↔ a.ts (Working tree)` })
  expect(store.getState().comparingRevision).toBeNull()
})

test("on a small screen the picker rises from the bottom as a sheet", async () => {
  spyOn(window, "matchMedia").mockImplementation(query => ({ matches: true, media: query, addEventListener: () => undefined, removeEventListener: () => undefined }) as unknown as MediaQueryList)
  publishWorkbench(KEY, { worktree: { id: "w1", root: "/repo" }, client: { refs: mock(async () => REFS) }, workbench: { batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false } } } as unknown as HostedWorkbench)
  await mountInApp(<CompareRevisionPicker target={FOLDER} />, app => app.getState().setComparingRevision(FOLDER))

  const sheet = document.querySelector('[role="dialog"]')!
  expect(sheet.getAttribute("data-slot")).toBe("sheet-content")
  expect(sheet.getAttribute("data-side")).toBe("bottom")
  expect(sheet.querySelector('[role="option"]')).not.toBeNull()
})

test("a folder picked at a tag opens a direct compare tab from the tag to the working tree", async () => {
  const { store, client } = await pick(FOLDER)

  expect(client.compare).not.toHaveBeenCalled()
  expect(shownTab(store, "compare")).toMatchObject({ base: { rev: FULL_TAG, path: "src" }, head: { path: "src" }, direct: true })
})
