import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { workbenchClient } from "./client"
import type { GitStatus, WorkbenchEvent } from "./schema"
import { useWorkbench, type Workbench } from "./use-workbench"

const KEY = "self:w1"
const STATUS: GitStatus = { branch: "main", staged: [], unstaged: [{ path: "a.ts", status: "M" }], untracked: [], truncated: false }
const STATUS_READ = "git/status"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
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
