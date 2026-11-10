import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "@/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { appRouter } from "@/router"
import { createAppStore, StoreContext } from "@/store"
import type { HostedWorkbench } from "../editors"
import type { GitRefs, GitStatus } from "../schema"
import { SourceControl } from "."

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

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function mount(status: GitStatus) {
  const client = {
    worktreeId: "w1",
    refs: async () => REFS,
    stashes: async () => ({ stashes: [] }),
    stage: mock(async (_paths: string[]) => undefined),
    commit: mock(async (_message: string, _amend?: boolean) => COMMAND),
  }
  const workbench = { status, documents: {}, batch: { sequence: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined, refresh: async () => undefined }
  const hosted = { worktree: { id: "w1", root: "/repo" }, client, workbench } as unknown as HostedWorkbench
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><TooltipProvider><SourceControl hosted={hosted} /></TooltipProvider></StoreContext.Provider>
    </RouterContextProvider>
  ))
  return client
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

test("stage sends the file's path", async () => {
  const client = await mount(STATUS)

  await act(async () => button("Stage src/app/main.ts")!.click())

  expect(client.stage).toHaveBeenCalledWith(["src/app/main.ts"])
})

test("commit waits for a message and then commits it", async () => {
  const client = await mount(STATUS)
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
