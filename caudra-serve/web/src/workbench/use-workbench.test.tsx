import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { workbenchClient } from "./client"
import { readDrafts } from "./drafts"
import type { GitStatus, WorkbenchEvent } from "./schema"
import { useWorkbench, WATCH_COALESCE, type Workbench } from "./use-workbench"

const KEY = "self:w1"
const STATUS: GitStatus = { branch: "main", conflicts: [], staged: [], unstaged: [{ path: "a.ts", status: "M" }], untracked: [], truncated: false }
const STATUS_READ = "git/status"
const DRAFT_PATH = "a.ts"
const SAVED = "saved\n"
const EDITED = "edited\n"
const SAVED_HASH = "a".repeat(64)

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  sessionStorage.clear()
})

/** A client that records each request and lets the test speak for the watch. */
function fakeClient() {
  const requests: string[] = []
  const watch = { tell: (_event: WorkbenchEvent) => undefined as void }
  const client = {
    connect: async (_kind: "watch" | "search", onEvent: (event: WorkbenchEvent) => void) => {
      requests.push("watch")
      watch.tell = onEvent
      return Object.assign(new EventTarget(), { close: () => undefined })
    },
    status: async () => { requests.push(STATUS_READ); return STATUS },
    tree: async (path: string) => { requests.push(`tree ${path}`); return { entries: [], truncated: false } },
  } as unknown as ReturnType<typeof workbenchClient>
  return { client, requests, watch }
}

async function render(client: ReturnType<typeof workbenchClient>, active: boolean) {
  const shown: { current: Workbench | null } = { current: null }
  function Probe() {
    shown.current = useWorkbench(KEY, client, active)
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(<Probe />))
  return shown
}

test("an inactive workbench opens no watch and reads nothing", async () => {
  const { client, requests } = fakeClient()
  await render(client, false)
  expect(requests).toEqual([])
})

test("the watch pushes the git status, so it is never read", async () => {
  const { client, requests, watch } = fakeClient()
  const workbench = await render(client, true)
  await act(async () => { watch.tell({ type: "ready" }); watch.tell({ type: "git", status: STATUS }) })
  expect(workbench.current?.status).toEqual(STATUS)
  await act(async () => { await workbench.current?.settle() })
  expect(requests).not.toContain(STATUS_READ)
})

test("before the watch is ready, settling reads the tree and status itself", async () => {
  const { client, requests } = fakeClient()
  const workbench = await render(client, true)
  await act(async () => { await workbench.current?.settle() })
  expect(requests).toEqual(["watch", "tree ", STATUS_READ])
  expect(workbench.current?.status).toEqual(STATUS)
})

test("a ready watch tells the views that read git to read it again", async () => {
  jest.useFakeTimers()
  const { client, watch } = fakeClient()
  const workbench = await render(client, true)
  const before = workbench.current!.batch
  await act(async () => { watch.tell({ type: "ready" }); jest.advanceTimersByTime(WATCH_COALESCE) })
  const batch = workbench.current!.batch
  expect(batch.moved).toBeGreaterThan(before.moved)
  expect(batch.git).toBe(true)
  expect(batch.all).toBe(true)
})

test.each<[string, boolean]>([
  ["a change that moved the repository tells the views that read git", true],
  ["a change to files alone leaves the views that read git alone", false],
])("%s", async (_, git) => {
  jest.useFakeTimers()
  const { client, watch } = fakeClient()
  const workbench = await render(client, true)
  await act(async () => { watch.tell({ type: "ready" }); jest.advanceTimersByTime(WATCH_COALESCE) })
  const before = workbench.current!.batch
  await act(async () => {
    watch.tell({ type: "changes", sequence: 1, paths: [DRAFT_PATH], structural: false, git, resync: false })
    jest.advanceTimersByTime(WATCH_COALESCE)
  })
  const batch = workbench.current!.batch
  expect(batch.sequence).toBe(before.sequence + 1)
  expect(batch.moved).toBe(git ? batch.sequence : before.moved)
  expect(batch.git).toBe(git)
  expect(batch.all).toBe(false)
  expect([...batch.paths]).toEqual([DRAFT_PATH])
})

test("a reload keeps the unsaved drafts though the backup has not run yet", async () => {
  const { client } = fakeClient()
  const workbench = await render(client, true)
  act(() => {
    workbench.current?.open(DRAFT_PATH)
    workbench.current?.update(DRAFT_PATH, (document) => ({ ...document, snapshot: { kind: "text", contents: SAVED, hash: SAVED_HASH }, draft: EDITED }))
  })

  window.dispatchEvent(new Event("beforeunload"))

  expect(readDrafts(KEY, sessionStorage)[DRAFT_PATH]?.draft).toBe(EDITED)
})
