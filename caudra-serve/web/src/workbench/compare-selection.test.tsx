import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"

import type { WorktreeRef } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import type { AppStore } from "@/store"
import type { CompareItem } from "@/workbench/compare"
import type { GitRefs } from "@/workbench/schema"
import { COMPARE_ACTIONS, useCompareActions } from "./compare-selection"
import { mountInApp, unmountAll } from "./source-control/testing"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const FILE = "src/a.ts"
const OTHER_FILE = "src/b.ts"
const TAG = "v1"
const REFS: GitRefs = {
  branches: [{ name: "main", target: "c1" }, { name: "feature", target: "c2" }], remotes: [], tags: [],
  current: "feature", upstream: null, remote_names: [], branch_states: { default: null, branches: [] }, fetched_at: null,
}
const SELECTED_FILE: CompareItem = { worktree: WORKTREE, rev: "c1", revLabel: TAG, path: OTHER_FILE, kind: "file" }
const SELECTED_FOLDER: CompareItem = { worktree: WORKTREE, path: "src", kind: "folder" }

afterEach(unmountAll)

function Actions({ worktree, readRefs }: { worktree: WorktreeRef | null; readRefs: () => Promise<GitRefs> }) {
  return useCompareActions(worktree, readRefs).map(action => <button key={action.id} onClick={action.run}>{action.label}</button>)
}

async function mount(prepare: (store: AppStore) => void, worktree: WorktreeRef | null = WORKTREE) {
  const readRefs = mock(async () => REFS)
  const { store } = await mountInApp(<Actions worktree={worktree} readRefs={readRefs} />, prepare)
  return { store, readRefs }
}

const labels = () => [...document.querySelectorAll("button")].map(button => button.textContent)
const run = (label: string) => act(async () => [...document.querySelectorAll("button")].find(button => button.textContent === label)!.click())
const shownTab = (store: AppStore, kind: string) => Object.values(store.getState().center.tabs).find(tab => tab.kind === kind)
const openFile = (store: AppStore) => store.getState().openFile(WORKTREE, FILE, { keep: true })

test("Compare branches reads the refs and compares the checked-out branch with another", async () => {
  const { store, readRefs } = await mount(() => undefined)
  expect(labels()).toEqual([COMPARE_ACTIONS.branches])

  await run(COMPARE_ACTIONS.branches)

  expect(readRefs).toHaveBeenCalledTimes(1)
  expect(shownTab(store, "compare")).toEqual({ kind: "compare", ...WORKTREE, base: { rev: "main" }, head: { rev: "feature" } })
})

test("with no worktree, only the active file's compares are offered", async () => {
  await mount(openFile, null)

  expect(labels()).toEqual([COMPARE_ACTIONS.withRevision])
})

test.each<[string, CompareItem | null, boolean]>([
  ["a selected file", SELECTED_FILE, true],
  ["a selected folder", SELECTED_FOLDER, false],
  ["nothing selected", null, false],
])("the active file compares with %s only where the selection allows it", async (_, selected, offered) => {
  const { store } = await mount(app => { openFile(app); if (selected) app.getState().setCompareSelection(selected) })

  expect(labels()).toEqual([COMPARE_ACTIONS.branches, ...offered ? [COMPARE_ACTIONS.withSelected] : [], COMPARE_ACTIONS.withRevision])
  if (!offered) return
  await run(COMPARE_ACTIONS.withSelected)
  expect(shownTab(store, "diff")).toEqual({ kind: "diff", ...WORKTREE, path: FILE, target: "compare", base: "c1", from: OTHER_FILE, label: `b.ts (${TAG}) ↔ a.ts (Working tree)` })
})

test("Compare active file with revision asks for a revision for the active file", async () => {
  const { store } = await mount(openFile)
  await run(COMPARE_ACTIONS.withRevision)

  expect(store.getState().comparingRevision).toEqual({ worktree: WORKTREE, path: FILE, kind: "file" })
})
