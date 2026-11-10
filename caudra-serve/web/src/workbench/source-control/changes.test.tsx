import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"

import { tabId, worktreeKey } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import type { GitRefs, GitStatus } from "../schema"
import { CHANGES_VIEW } from "./file-view"
import { mountSourceControl, unmountAll } from "./testing"

const STATUS: GitStatus = {
  branch: "main",
  conflicts: [],
  staged: [{ path: "a.ts", status: "M" }],
  unstaged: [{ path: "src/app/main.ts", status: "M" }],
  untracked: [{ path: "notes.txt", status: "U" }],
  truncated: false,
}
const REFS: GitRefs = { branches: [{ name: "main", target: "c1" }], remotes: [], tags: [], current: "main", upstream: null, remote_names: ["origin"] }
const COMMAND = { stdout: "", stderr: "", truncated: false }
const MESSAGE = "fix: the thing"
const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const RENAME = { path: "src/b.ts", from: "src/a.ts", status: "R" as const }

afterEach(() => { unmountAll(); localStorage.clear() })

async function mount(status: GitStatus) {
  const client = {
    refs: async () => REFS,
    graph: () => new Promise(() => undefined),
    stashes: async () => ({ stashes: [] }),
    stage: mock(async (_paths: string[]) => undefined),
    commit: mock(async (_message: string, _amend?: boolean) => COMMAND),
  }
  return { client, ...await mountSourceControl(client, status) }
}

const region = (name: string) => document.querySelector<HTMLElement>(`section[aria-label="${name}"]`)
const button = (name: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)
const commitButton = () => [...document.querySelectorAll<HTMLButtonElement>("button[type=submit]")].find(element => element.textContent === "Commit")!

function type(text: string) {
  const field = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Commit message"]')!
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, text)
  field.dispatchEvent(new Event("input", { bubbles: true }))
}

test("staged files, then changes with untracked files among them; an empty merge group stays hidden", async () => {
  await mount(STATUS)

  expect(region("Merge Changes")).toBeNull()
  expect(region("Staged Changes")!.textContent).toContain("a.ts")
  const changes = region("Changes")!
  expect(changes.querySelector('[aria-label="Git status M src/app/main.ts"]')).not.toBeNull()
  expect(changes.querySelector('[aria-label="Git status U notes.txt"]')).not.toBeNull()
  expect(changes.querySelector('[aria-label="Discard notes.txt"]')).not.toBeNull()
})

test("changes show in folders unless the stored view is a list", async () => {
  const folder = () => region("Changes")!.querySelector('button[aria-expanded][title="src/app"]')
  await mount(STATUS)
  expect(folder()).not.toBeNull()
  unmountAll()

  localStorage.setItem(CHANGES_VIEW, "list")
  await mount(STATUS)
  expect(folder()).toBeNull()
  expect(region("Changes")!.querySelector('[aria-label="Git status M src/app/main.ts"]')!.textContent).toContain("src/app")
})

test.each([["Staged Changes", "a.ts"], ["Changes", "src/app/main.ts"]])("Open File in %s opens %s and selects it in Files", async (group, path) => {
  const { store, router } = await mount(STATUS)

  await act(async () => region(group)!.querySelector<HTMLButtonElement>(`button[aria-label="Open File ${path}"]`)!.click())

  const tab = { kind: "file" as const, ...WORKTREE, path }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
  expect(store.getState().revealPath[worktreeKey(WORKTREE)]?.path).toBe(path)
  expect(router.state.location.search).toMatchObject({ panel: "files" })
})

test("Open File is off for a deleted file", async () => {
  await mount({ ...STATUS, unstaged: [{ path: "gone.ts", status: "D" }] })

  expect(button("Open File gone.ts")!.disabled).toBe(true)
})

test("stage sends the file's path", async () => {
  const { client } = await mount(STATUS)

  await act(async () => button("Stage src/app/main.ts")!.click())

  expect(client.stage).toHaveBeenCalledWith(["src/app/main.ts"])
})

test("a rename is one row reading new ← old, which stages both paths and opens its diff from the old path", async () => {
  const { client, store } = await mount({ ...STATUS, unstaged: [RENAME] })
  const row = region("Changes")!.querySelector<HTMLButtonElement>(`[aria-label="Git status R ${RENAME.path}"]`)!
  expect(row.textContent).toContain(`← ${RENAME.from}`)

  await act(async () => button(`Stage ${RENAME.path}`)!.click())
  expect(client.stage).toHaveBeenCalledWith([RENAME.path, RENAME.from])
  await act(async () => row.click())

  const tab = { kind: "diff" as const, ...WORKTREE, path: RENAME.path, from: RENAME.from, target: "working" as const }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
})

test("commit waits for a message and then commits it", async () => {
  const { client } = await mount(STATUS)
  expect(commitButton().disabled).toBe(true)

  await act(async () => type(MESSAGE))
  expect(commitButton().disabled).toBe(false)
  await act(async () => commitButton().click())

  expect(client.commit).toHaveBeenCalledWith(MESSAGE, false)
})

test("nothing staged keeps commit disabled whatever the message", async () => {
  await mount({ ...STATUS, staged: [] })

  await act(async () => type(MESSAGE))

  expect(region("Staged Changes")).toBeNull()
  expect(commitButton().disabled).toBe(true)
})
