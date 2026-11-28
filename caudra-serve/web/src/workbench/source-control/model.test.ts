import { expect, test } from "bun:test"

import type { GitRefs, GitStatus } from "@/workbench/schema"
import { isTree } from "./file-view"
import { changeLines, changePaths, changeRows, changeTitle, commitBlocker, commitLabel, groupEntries, linePaths, primaryCommit, syncState, type CommitMode, type Sync } from "./model"

const STATUS: GitStatus = {
  branch: "main",
  conflicts: [],
  staged: [{ path: "a.ts", status: "M" }],
  unstaged: [{ path: "src/app/main.ts", status: "M" }, { path: "src/lib/util.ts", status: "D" }],
  untracked: [{ path: "notes.txt", status: "U" }],
  truncated: false,
  operation: null,
}
const UPSTREAM = { name: "origin/main", tip: "b", ahead: 0, behind: 0, merge_base: "b" }
const REFS: GitRefs = { branches: [], remotes: [], tags: [], current: "main", upstream: UPSTREAM, remote_names: ["origin"], branch_states: { default: null, branches: [] }, fetched_at: null }
const MESSAGE = "fix: things"
const NESTED = { path: "vendor/kev", status: "U" as const, repository: true as const }
const BESIDE = { path: "vendor/notes.txt", status: "U" as const }

test("untracked files list among the changes", () => {
  expect(groupEntries(STATUS, "unstaged").map(entry => entry.path)).toEqual(["src/app/main.ts", "src/lib/util.ts", "notes.txt"])
  expect(groupEntries(null, "staged")).toEqual([])
})

test("a list shows each file by name beside its folder", () => {
  expect(changeRows(groupEntries(STATUS, "unstaged"), false, new Set())).toEqual([
    { kind: "file", path: "src/app/main.ts", name: "main.ts", directory: "src/app", depth: 0, status: "M" },
    { kind: "file", path: "src/lib/util.ts", name: "util.ts", directory: "src/lib", depth: 0, status: "D" },
    { kind: "file", path: "notes.txt", name: "notes.txt", directory: "", depth: 0, status: "U" },
  ])
})

test("a nested repository is a row that stages and discards nothing, nor does its folder or group for it", () => {
  const lines = changeLines({ ...STATUS, staged: [], unstaged: [], untracked: [NESTED, BESIDE] }, true, new Set(), {})
  expect(lines.map(line => line.kind === "group" ? line.group : line.row.path)).toEqual(["unstaged", "vendor", NESTED.path, BESIDE.path])
  expect(lines[2]).toMatchObject({ row: { kind: "file", repository: true } })
  expect(lines.map(linePaths)).toEqual([[BESIDE.path], [BESIDE.path], [], [BESIDE.path]])
})

test.each<[string | null, boolean]>([[null, true], ["tree", true], ["list", false]])("a stored view of %p shows a tree: %p", (stored, tree) => {
  expect(isTree(stored)).toBe(tree)
})

test("a tree folds single folders, lists a folder's files, and hides a closed folder's", () => {
  const entries = [{ path: "src/app/main.ts", status: "M" as const }, { path: "src/app/view.ts", status: "A" as const }, { path: "README.md", status: "M" as const }]
  const rows = changeRows(entries, true, new Set())
  expect(rows.map(row => [row.kind, row.name, row.depth])).toEqual([["folder", "src/app", 0], ["file", "main.ts", 1], ["file", "view.ts", 1], ["file", "README.md", 0]])
  expect(rows[0]).toMatchObject({ path: "src/app", paths: ["src/app/main.ts", "src/app/view.ts"], open: true })
  expect(rows[1]).toMatchObject({ directory: "" })
  expect(changeRows(entries, true, new Set(["src/app"])).map(row => row.name)).toEqual(["src/app", "README.md"])
})

test("a rename sits under its new path, and its folder stages the path it left too", () => {
  const rename = { path: "lib/new.ts", from: "src/old.ts", status: "R" as const }
  const rows = changeRows([rename], true, new Set())
  expect(rows).toMatchObject([{ kind: "folder", path: "lib", paths: ["lib/new.ts", "src/old.ts"] }, { kind: "file", path: "lib/new.ts", from: "src/old.ts", name: "new.ts" }])
  expect(changePaths(rename)).toEqual(["lib/new.ts", "src/old.ts"])
  expect(changeTitle(rename)).toBe("src/old.ts → lib/new.ts")
})

test.each<[string, Partial<GitStatus>, string, string | null, CommitMode, string | null]>([
  ["conflicts come first", { conflicts: [{ path: "a.ts", status: "!" }] }, "", "Push", {}, "Resolve the merge conflicts and stage the files first"],
  ["a running operation", {}, MESSAGE, "Push", {}, "Wait for Push to finish"],
  ["nothing staged", { staged: [] }, MESSAGE, null, {}, "Stage changes to commit"],
  ["tracked changes with nothing staged", { staged: [] }, MESSAGE, null, { all: true }, null],
  ["only untracked files", { staged: [], unstaged: [] }, MESSAGE, null, { all: true }, "No tracked file has changes to commit"],
  ["an empty message", {}, "  \n", null, {}, "Type a commit message"],
  ["amend needs neither staged files nor a message", { staged: [] }, "", null, { amend: true }, null],
  ["amend tracked needs no tracked change", { staged: [], unstaged: [] }, "", null, { amend: true, all: true }, null],
  ["ready", {}, MESSAGE, null, {}, null],
])("commit blocker: %s", (_, change, message, running, mode, expected) => {
  expect(commitBlocker({ ...STATUS, ...change }, message, running, mode)).toBe(expected)
})

test.each<[string, Partial<GitStatus>, CommitMode, string]>([
  ["staged changes commit as they are", {}, {}, "Commit"],
  ["tracked changes commit when nothing is staged", { staged: [] }, { all: true }, "Commit Tracked"],
  ["only untracked files leave a plain commit", { staged: [], unstaged: [] }, {}, "Commit"],
])("primary commit: %s", (_, change, mode, label) => {
  expect(primaryCommit({ ...STATUS, ...change })).toEqual(mode)
  expect(commitLabel(mode)).toBe(label)
})

test("labels name every commit option", () => {
  expect(commitLabel({ amend: true, all: true })).toBe("Commit Tracked (Amend)")
  expect(commitLabel({ push: true })).toBe("Commit & Push")
})

test.each<[string, GitRefs | null, Sync]>([
  ["loading", null, { kind: "loading" }],
  ["detached", { ...REFS, current: null }, { kind: "detached" }],
  ["no upstream", { ...REFS, upstream: null }, { kind: "publish" }],
  ["an upstream that is gone", { ...REFS, upstream: { ...UPSTREAM, tip: null } }, { kind: "publish" }],
  ["no remote", { ...REFS, upstream: null, remote_names: [] }, { kind: "no-remote" }],
  ["ahead and behind", { ...REFS, upstream: { ...UPSTREAM, ahead: 2, behind: 1 } }, { kind: "sync", ahead: 2, behind: 1 }],
  ["up to date", REFS, { kind: "fetch" }],
])("sync state: %s", (_, refs, expected) => {
  expect(syncState(refs)).toEqual(expected)
})
