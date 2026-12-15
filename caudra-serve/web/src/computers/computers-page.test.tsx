import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { computerPath, computersPath, type Computer, type RuntimeStatus } from "@/computers/api"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { ComputersPage, NO_COMPUTERS, NO_SERVICE } from "./computers-page"
import { DOWNLOAD_KERNEL, DOWNLOADING_KERNEL, KERNEL_FAILED, STOP_AND_REMOVE } from "./parts"

const LIST = computersPath()
const RUNTIME = `${LIST}/runtime`
const INSTALL = `${RUNTIME}/install`
const IMAGES = `${LIST}/images`
const KERNEL_URL = "https://example.test/libkrunfw.so"
const NAME = "dev"
const STOPPED_NAME = "old"
const NO_CONTENT = 204
const MISSING: RuntimeStatus = { installed: false, download: KERNEL_URL, install: { state: "idle" } }
const INSTALLED: RuntimeStatus = { installed: true, install: { state: "idle" } }
const DISK_FULL = "no space left on device"

interface Sent {
  path: string
  method: string
  body: unknown
}

type Answer = (path: string, method: string) => Response | undefined

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function computer(name: string, state: Computer["state"]): Computer {
  return {
    name, id: `cmp_${name}`, image: "ghcr.io/caudra/computer-dev-ubuntu:latest", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16,
    network: "public", project: null, created_by: "user", created_ms: 1, used_ms: Date.now(), capabilities: { desktop: false, a11y: false, user: "ubuntu" },
  }
}

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** The Computers page on a server whose answers `answer` gives, the catalog empty, never answering what it leaves out. */
async function mount(answer: Answer) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") sent.push({ path, method, body: init?.body ? (JSON.parse(String(init.body)) as unknown) : null })
      if (path === IMAGES) return Response.json([])
      return answer(path, method) ?? new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/hub/computers"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><ComputersPage /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, store }
}

const server = (computers: Computer[], runtime: RuntimeStatus, more: Answer = () => undefined): Answer => (path, method) => {
  if (path === LIST && method === "GET") return Response.json(computers)
  if (path === RUNTIME) return Response.json(runtime)
  return more(path, method)
}

test("while the kernel is missing, the page asks to download it, sends the consent, and shows the download", async () => {
  const { sent } = await mount(server([], MISSING, (path) => (path === INSTALL ? Response.json({ ...MISSING, install: { state: "downloading" } }, { status: 202 }) : undefined)))
  const card = testId("computers-runtime")!
  expect(card.textContent).toContain(KERNEL_URL)
  expect(testId("computer-new")!.hasAttribute("disabled")).toBe(true)
  expect(testId("computers-empty")).toBeNull()

  const download = testId("computers-download-kernel")!
  expect(download.textContent).toBe(DOWNLOAD_KERNEL)
  await act(async () => download.click())
  await settled()

  expect(sent).toEqual([{ path: INSTALL, method: "POST", body: { consent: true } }])
  expect(testId("computers-download-kernel")!.textContent).toBe(DOWNLOADING_KERNEL)
  expect(testId("computers-download-kernel")!.hasAttribute("disabled")).toBe(true)
})

test("a download that failed says why and offers to try again", async () => {
  await mount(server([], { ...MISSING, install: { state: "failed", error: DISK_FULL } }))
  expect(testId("computers-runtime")!.textContent).toContain(`${KERNEL_FAILED}: ${DISK_FULL}`)
})

test("the card leaves once the kernel is installed, and with no computers the page says how to get one", async () => {
  await mount(server([], INSTALLED))
  expect(testId("computers-runtime")).toBeNull()
  expect(testId("computers-empty")!.textContent).toContain(NO_COMPUTERS)
  expect(testId("computer-new")!.hasAttribute("disabled")).toBe(false)
})

test("a server that runs no computers says so, and offers none", async () => {
  await mount((path) => (path === LIST ? Response.json({ error: "this server runs no computers", reason: "unavailable" }, { status: 404 }) : undefined))
  expect(testId("computers-unavailable")!.textContent).toContain(NO_SERVICE)
  expect(testId("computer-new")).toBeNull()
})

test("each computer offers what its state allows, and removing a running one stops it first", async () => {
  const { sent } = await mount(server([computer(NAME, "running"), computer(STOPPED_NAME, "stopped")], INSTALLED, (path, method) =>
    path === `${computerPath(NAME)}?stop=true` && method === "DELETE" ? new Response(null, { status: NO_CONTENT }) : undefined
  ))
  const rows = [...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')]
  expect(rows.map((row) => row.dataset.computer)).toEqual([NAME, STOPPED_NAME])
  const [running, stopped] = rows as [HTMLElement, HTMLElement]
  expect([testId("computer-stop", running), testId("computer-open-terminal", running), testId("computer-start", running)].map((button) => button !== null)).toEqual([true, true, false])
  expect([testId("computer-stop", stopped), testId("computer-open-terminal", stopped), testId("computer-start", stopped)].map((button) => button !== null)).toEqual([false, false, true])

  await act(async () => testId("computer-remove", running)!.click())
  const confirm = testId("computer-remove-confirm")!
  expect(confirm.textContent).toBe(STOP_AND_REMOVE)
  await act(async () => confirm.click())
  await settled()

  expect(sent).toEqual([{ path: `${computerPath(NAME)}?stop=true`, method: "DELETE", body: null }])
  expect([...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')].map((row) => row.dataset.computer)).toEqual([STOPPED_NAME])
})
