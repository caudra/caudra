import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { WorkbenchError, type FileRead, type workbenchClient } from "@/workbench/client"
import { readDrafts } from "./drafts"
import type { Document } from "@/workbench/model"
import type { GitStatus, WorkbenchEvent } from "@/workbench/schema"
import { useWorkbench, WATCH_COALESCE, type Workbench } from "./use-workbench"

const KEY = "self:w1"
const STATUS: GitStatus = { branch: "main", conflicts: [], staged: [], unstaged: [{ path: "a.ts", status: "M" }], untracked: [], truncated: false, operation: null }
const STATUS_READ = "git/status"
const DRAFT_PATH = "a.ts"
const SAVED = "saved\n"
const EDITED = "edited\n"
const SAVED_HASH = "a".repeat(64)
const SAVED_ETAG = `"${SAVED_HASH}"`
const DRAFT_READ = `read ${DRAFT_PATH}`
const LARGE_PATH = "talk.mp4"
const TOO_LARGE = "File is too large to open"
const GONE = "The file is gone"
const STREAM = { contentType: "video/mp4", bytes: 9 * 1024 * 1024, version: "c".repeat(32) }
const NEXT_VERSION = "d".repeat(32)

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
  const watch = { tell: (_event: WorkbenchEvent) => undefined as void, origin: "" }
  const client = {
    connect: async (_kind: "watch" | "search", onEvent: (event: WorkbenchEvent) => void, origin: string) => {
      requests.push("watch")
      watch.origin = origin
      watch.tell = onEvent
      return Object.assign(new EventTarget(), { close: () => undefined })
    },
    status: async () => { requests.push(STATUS_READ); return STATUS },
    tree: async (path: string) => { requests.push(`tree ${path}`); return { entries: [], truncated: false } },
    read: async (path: string, options: { etag?: string } = {}): Promise<FileRead> => {
      requests.push(options.etag ? `read ${path} if ${options.etag}` : `read ${path}`)
      if (options.etag === SAVED_ETAG) return { status: 304, hash: SAVED_HASH }
      return { status: 200, hash: SAVED_HASH, etag: SAVED_ETAG, binary: false, contentType: "text/plain", contentRange: null, bytes: new TextEncoder().encode(SAVED).buffer }
    },
  } as unknown as ReturnType<typeof workbenchClient>
  return { client, requests, watch }
}

async function mount(client: ReturnType<typeof workbenchClient>, active: boolean, repository = true) {
  const shown: { current: Workbench | null } = { current: null }
  function Probe({ active }: { active: boolean }) {
    shown.current = useWorkbench(KEY, client, active, repository)
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(<Probe active={active} />))
  return { shown, show: () => act(async () => root.render(<Probe active />)) }
}

async function render(client: ReturnType<typeof workbenchClient>, active: boolean, repository = true) {
  return (await mount(client, active, repository)).shown
}

async function open(workbench: { current: Workbench | null }, path: string) {
  await act(async () => workbench.current?.open(path))
  await act(async () => undefined)
}

test("an inactive workbench opens no watch and reads nothing", async () => {
  const { client, requests } = fakeClient()
  await render(client, false)
  expect(requests).toEqual([])
})

test("every text replacement advances the revision, including reopening a path", async () => {
  const { client } = fakeClient()
  const workbench = await render(client, true)
  await open(workbench, DRAFT_PATH)
  const first = workbench.current!.documents[DRAFT_PATH].revision
  await act(async () => workbench.current!.update(DRAFT_PATH, document => ({ ...document, draft: EDITED })))
  const second = workbench.current!.documents[DRAFT_PATH].revision
  expect(second).toBeGreaterThan(first)
  await act(async () => workbench.current!.update(DRAFT_PATH, document => ({ ...document, saving: true })))
  expect(workbench.current!.documents[DRAFT_PATH].revision).toBe(second)
  await act(async () => workbench.current!.close(DRAFT_PATH))
  await open(workbench, DRAFT_PATH)
  expect(workbench.current!.documents[DRAFT_PATH].revision).toBeGreaterThan(second)
})

test("the watch pushes the git status, so it is never read", async () => {
  const { client, requests, watch } = fakeClient()
  const workbench = await render(client, true)
  await act(async () => { watch.tell({ type: "ready" }); watch.tell({ type: "git", status: STATUS }) })
  expect(watch.origin).toBe(window.location.origin)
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

test("a listing and a status read again unchanged leave the workbench as it was", async () => {
  const { client, watch } = fakeClient()
  client.status = async () => structuredClone(STATUS)
  const workbench = await render(client, true)
  await act(async () => { await workbench.current?.settle() })
  const settled = workbench.current
  await act(async () => { await workbench.current?.settle() })
  await act(async () => { watch.tell({ type: "git", status: structuredClone(STATUS) }) })
  expect(workbench.current).toBe(settled)
})

test("a folder that lists changes the listings, but leaves the workbench as it was", async () => {
  const { client } = fakeClient()
  const workbench = await render(client, false)
  const before = workbench.current
  await act(async () => { await workbench.current?.loadChildren("src") })
  expect(workbench.current).toBe(before)
  expect(workbench.current?.listings.get()).toEqual({ src: { entries: [], truncated: false } })
})

test("outside a repository, settling reads the tree but no status", async () => {
  const { client, requests } = fakeClient()
  const workbench = await render(client, true, false)
  await act(async () => { await workbench.current?.settle() })
  expect(requests).toEqual(["watch", "tree "])
  expect(workbench.current?.error).toBeNull()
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

test("an opened file is read before the watch is ready", async () => {
  const { client, requests } = fakeClient()
  const workbench = await render(client, true)
  await open(workbench, DRAFT_PATH)
  expect(requests).toContain(DRAFT_READ)
  expect(workbench.current?.documents[DRAFT_PATH]?.snapshot).toEqual({ kind: "text", contents: SAVED, hash: SAVED_HASH })
})

test("an inactive workbench reads an opened file only once it is shown", async () => {
  const { client, requests } = fakeClient()
  const { shown, show } = await mount(client, false)
  await open(shown, DRAFT_PATH)
  expect(requests).toEqual([])
  await show()
  await act(async () => undefined)
  expect(requests).toContain(DRAFT_READ)
  expect(shown.current?.documents[DRAFT_PATH]?.snapshot?.hash).toBe(SAVED_HASH)
})

test("a ready watch reads an open file again only if it changed", async () => {
  jest.useFakeTimers()
  const { client, requests, watch } = fakeClient()
  const workbench = await render(client, true)
  await open(workbench, DRAFT_PATH)
  await act(async () => { watch.tell({ type: "ready" }); jest.advanceTimersByTime(WATCH_COALESCE) })
  expect(requests.filter(request => request.startsWith(DRAFT_READ))).toEqual([DRAFT_READ, `${DRAFT_READ} if ${SAVED_ETAG}`])
  expect(workbench.current?.documents[DRAFT_PATH]?.snapshot?.hash).toBe(SAVED_HASH)
})

test.each<[string, number | null, Document["snapshot"], string | null]>([
  ["a PDF, audio or video file streams at the version a probe names", null, { kind: "stream", ...STREAM }, null],
  ["any other file keeps the refusal of its read", 415, null, TOO_LARGE],
  ["a file gone before its probe is removed", 404, null, GONE],
])("past what a read holds, %s", async (_, refused, snapshot, error) => {
  const { client, requests } = fakeClient()
  client.read = async (path: string) => { requests.push(`read ${path}`); throw new WorkbenchError(413, TOO_LARGE) }
  client.probe = async (path: string) => {
    requests.push(`probe ${path}`)
    if (refused !== null) throw new WorkbenchError(refused, refused === 404 ? GONE : "")
    return STREAM
  }
  const workbench = await render(client, true)
  await open(workbench, LARGE_PATH)
  expect(requests).toEqual(["watch", `read ${LARGE_PATH}`, `probe ${LARGE_PATH}`])
  expect(workbench.current?.documents[LARGE_PATH]).toMatchObject({ snapshot, error, issue: refused === 404 ? "removed" : null })
})

test("a streamed file the viewer found changed stays noticed until the watch reads its new version", async () => {
  jest.useFakeTimers()
  const { client, watch } = fakeClient()
  let version = STREAM.version
  client.read = async () => { throw new WorkbenchError(413, TOO_LARGE) }
  client.probe = async () => ({ ...STREAM, version })
  const workbench = await render(client, true)
  await open(workbench, LARGE_PATH)
  await act(async () => workbench.current!.update(LARGE_PATH, document => ({ ...document, issue: "external" })))

  await act(async () => { watch.tell({ type: "ready" }); jest.advanceTimersByTime(WATCH_COALESCE) })
  expect(workbench.current?.documents[LARGE_PATH]).toMatchObject({ snapshot: { version: STREAM.version }, issue: "external" })
  version = NEXT_VERSION
  await act(async () => {
    watch.tell({ type: "changes", sequence: 1, paths: [LARGE_PATH], structural: false, git: false, resync: false })
    jest.advanceTimersByTime(WATCH_COALESCE)
  })
  expect(workbench.current?.documents[LARGE_PATH]).toMatchObject({ snapshot: { version: NEXT_VERSION }, issue: null })
})

test("a reload keeps the unsaved drafts though the backup has not run yet", async () => {
  const { client } = fakeClient()
  const workbench = await render(client, true)
  await act(async () => {
    workbench.current?.open(DRAFT_PATH)
    workbench.current?.update(DRAFT_PATH, (document) => ({ ...document, snapshot: { kind: "text", contents: SAVED, hash: SAVED_HASH }, draft: EDITED }))
  })

  window.dispatchEvent(new Event("beforeunload"))

  expect(readDrafts(KEY, sessionStorage)[DRAFT_PATH]?.draft).toBe(EDITED)
})
