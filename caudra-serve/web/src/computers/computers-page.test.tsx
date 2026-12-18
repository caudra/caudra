import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { linkedNode, listing, LINKED } from "@/chat/machine/fixtures"
import { computerPath, computersPath, type Computer, type RuntimeStatus } from "@/computers/api"
import type { LinkedNode } from "@/nodes/api"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { ComputersPage, NO_COMPUTERS, NO_SERVICE, OFFLINE_LISTED, OFFLINE_UNLISTED } from "./computers-page"
import { DOWNLOAD_KERNEL, DOWNLOADING_KERNEL, KERNEL_FAILED, STOP_AND_REMOVE, TRY_AGAIN } from "./parts"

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
const LINKED_LIST = computersPath(LINKED)
const LINKED_RUNTIME = `${LINKED_LIST}/runtime`
const LINKED_NAME = "remote-dev"
const LINKED_IMAGE = "docker.io/library/debian:stable"

interface Sent {
  path: string
  method: string
  body: unknown
}

type Answer = (path: string, method: string) => Response | Promise<Response> | undefined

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

/** Opens row `row`'s menu and chooses Remove, which asks first. */
async function removeFrom(row: HTMLElement) {
  await act(async () => testId("computer-menu", row)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  await act(async () => testId("computer-remove")!.click())
}

/** The Computers page on a server whose answers `answer` gives, linked to `nodes`, each catalog empty, never answering
 * what it leaves out. */
async function mount(answer: Answer, address = "/hub/computers", nodes: LinkedNode[] = []) {
  const sent: Sent[] = []
  const read: string[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method === "GET") read.push(path)
      else sent.push({ path, method, body: init?.body ? (JSON.parse(String(init.body)) as unknown) : null })
      return answer(path, method) ?? (path.endsWith("/computers/images") ? Response.json([]) : new Promise<Response>(() => undefined))
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  store.setState({ nodeListing: listing(...nodes) })
  const router = appRouter(createMemoryHistory({ initialEntries: [address] }))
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
  return { sent, read, store }
}

/** What the server holds, which an answer from `more` may change. */
interface Held {
  computers: Computer[]
  runtime: RuntimeStatus
}

const server = (held: Held, more: Answer = () => undefined): Answer => (path, method) => {
  if (path === LIST && method === "GET") return Response.json(held.computers)
  if (path === RUNTIME) return Response.json(held.runtime)
  return more(path, method)
}

test("while the kernel is missing, the page asks to download it, sends the consent, and shows the download", async () => {
  const held: Held = { computers: [], runtime: MISSING }
  const { sent } = await mount(server(held, (path) => {
    if (path !== INSTALL) return undefined
    held.runtime = { ...MISSING, install: { state: "downloading" } }
    return Response.json(held.runtime, { status: 202 })
  }))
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
  await mount(server({ computers: [], runtime: { ...MISSING, install: { state: "failed", error: DISK_FULL } } }))
  expect(testId("computers-runtime")!.textContent).toContain(`${KERNEL_FAILED}: ${DISK_FULL}`)
})

test("the card leaves once the kernel is installed, and with no computers the page says how to get one", async () => {
  await mount(server({ computers: [], runtime: INSTALLED }))
  expect(testId("computers-runtime")).toBeNull()
  expect(testId("computers-empty")!.textContent).toContain(NO_COMPUTERS)
  expect(testId("computer-new")!.hasAttribute("disabled")).toBe(false)
})

test.each([
  ["with its reason", Response.json({ error: "this server runs no computers", reason: "unavailable" }, { status: 404 })],
  ["as a bare 404, from a server without the routes", new Response("Not Found", { status: 404 })],
])("a server that runs no computers says so %s, and offers none", async (_, refusal) => {
  await mount((path) => (path === LIST ? refusal.clone() : undefined))
  expect(testId("computers-unavailable")!.textContent).toContain(NO_SERVICE)
  expect(testId("computer-new")).toBeNull()
})

test("each computer offers what its state allows, and removing a running one stops it first", async () => {
  const held: Held = { computers: [computer(NAME, "running"), computer(STOPPED_NAME, "stopped")], runtime: INSTALLED }
  const { sent } = await mount(server(held, (path, method) => {
    if (path !== `${computerPath(NAME)}?stop=true` || method !== "DELETE") return undefined
    held.computers = held.computers.filter((known) => known.name !== NAME)
    return new Response(null, { status: NO_CONTENT })
  }))
  const rows = [...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')]
  expect(rows.map((row) => row.dataset.computer)).toEqual([NAME, STOPPED_NAME])
  const [running, stopped] = rows as [HTMLElement, HTMLElement]
  expect([testId("computer-stop", running), testId("computer-open-terminal", running), testId("computer-start", running)].map((button) => button !== null)).toEqual([true, true, false])
  expect([testId("computer-stop", stopped), testId("computer-open-terminal", stopped), testId("computer-start", stopped)].map((button) => button !== null)).toEqual([false, false, true])

  expect(testId("computer-remove", running)).toBeNull()
  await removeFrom(running)
  const confirm = testId("computer-remove-confirm")!
  expect(confirm.textContent).toBe(STOP_AND_REMOVE)
  await act(async () => confirm.click())
  await settled()

  expect(sent).toEqual([{ path: `${computerPath(NAME)}?stop=true`, method: "DELETE", body: null }])
  expect([...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')].map((row) => row.dataset.computer)).toEqual([STOPPED_NAME])
})

test.each(["starting", "running", "paused"] as const)("a %s computer offers Stop, and removing it stops it first", async (state) => {
  await mount(server({ computers: [computer(NAME, state)], runtime: INSTALLED }))
  const row = testId("computer-row")!
  expect(testId("computer-stop", row)).not.toBeNull()
  expect(testId("computer-open-terminal", row) !== null).toBe(state === "running")

  await removeFrom(row)
  expect(testId("computer-remove-confirm")!.textContent).toBe(STOP_AND_REMOVE)
})

test.each([
  ["ready", true],
  ["starting", false],
  ["failed", false],
] as const)("a running computer whose desktop is %s offers to open it only once it is ready", async (state, offered) => {
  const desktop: Computer = {
    ...computer(NAME, "running"),
    capabilities: { desktop: true, a11y: true, user: "ubuntu" },
    desktop: state === "failed" ? { state, reason: DISK_FULL } : { state },
  }
  await mount(server({ computers: [desktop, computer(STOPPED_NAME, "running")], runtime: INSTALLED }))
  const [withDesktop, without] = [...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')] as [HTMLElement, HTMLElement]
  expect(testId("computer-open-desktop", withDesktop) !== null).toBe(offered)
  expect(testId("computer-open-desktop", without)).toBeNull()
})

test("a kernel that does not read says why, and Try again reads it again", async () => {
  let broken = true
  await mount((path) => {
    if (path === LIST) return Response.json([])
    if (path === RUNTIME) return broken ? Response.json({ error: DISK_FULL, reason: "failed" }, { status: 500 }) : Response.json(INSTALLED)
    return undefined
  })
  const failed = testId("computers-runtime-failed")!
  expect(failed.textContent).toContain(DISK_FULL)

  broken = false
  await act(async () => within(failed.parentElement!, TRY_AGAIN).click())
  await settled()
  expect(testId("computers-runtime-failed")).toBeNull()
  expect(testId("computers-empty")).not.toBeNull()
})

test("a stop shows the computer stopped as soon as the server answers, its button busy until then", async () => {
  let answer: (response: Response) => void = () => undefined
  let listed = false
  await mount((path, method) => {
    if (path === RUNTIME) return Response.json(INSTALLED)
    if (path === LIST && method === "GET" && !listed) {
      listed = true
      return Response.json([computer(NAME, "running")])
    }
    if (path === `${computerPath(NAME)}/stop`) return new Promise<Response>((resolve) => { answer = resolve })
    return undefined
  })
  await act(async () => testId("computer-stop")!.click())
  expect(testId("computer-stop")!.getAttribute("aria-busy")).toBe("true")
  expect(testId("computer-start")).toBeNull()

  await act(async () => answer(Response.json(computer(NAME, "stopped"))))
  await settled()
  expect(testId("computer-state")!.dataset.state).toBe("stopped")
  expect(testId("computer-start")!.getAttribute("aria-busy")).toBe("false")
})

test("a catalog that does not read says why, offers to read it again, and leaves an image reference to type", async () => {
  let broken = true
  await mount(server({ computers: [], runtime: INSTALLED }, (path) => {
    if (path !== IMAGES) return undefined
    return broken ? Response.json({ error: DISK_FULL, reason: "failed" }, { status: 500 }) : Response.json([])
  }), "/hub/computers?create=true")
  const failed = testId("computer-images-failed")!
  expect(failed.textContent).toContain(DISK_FULL)
  expect(testId("computer-create-reference")).not.toBeNull()

  broken = false
  await act(async () => within(failed.parentElement!, TRY_AGAIN).click())
  await settled()
  expect(testId("computer-images-failed")).toBeNull()
})

/** A server whose own node runs `own` and whose linked machine runs `linked`, each with `runtime`. */
const machines = (own: Computer[], linked: Computer[], runtime: { own: RuntimeStatus; linked: RuntimeStatus }): Answer => (path, method) => {
  if (method !== "GET") return undefined
  if (path === LIST) return Response.json(own)
  if (path === RUNTIME) return Response.json(runtime.own)
  if (path === LINKED_LIST) return Response.json(linked)
  if (path === LINKED_RUNTIME) return Response.json(runtime.linked)
  return undefined
}

const rowsIn = (section: HTMLElement) => [...section.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')].map((row) => row.dataset.computer)
const sections = () => [...document.querySelectorAll<HTMLElement>('[data-testid="computers-machine"]')]

test("with a linked machine, each machine's computers list under it", async () => {
  await mount(machines([computer(NAME, "running")], [computer(LINKED_NAME, "running")], { own: INSTALLED, linked: INSTALLED }), undefined, [linkedNode()])
  expect(sections().map((section) => [section.dataset.node, rowsIn(section)])).toEqual([["self", [NAME]], [LINKED, [LINKED_NAME]]])
  expect(testId("computer-open-terminal", sections()[1]!)).not.toBeNull()
})

test("a machine that went offline keeps its last listed computers and offers nothing on them", async () => {
  const { store } = await mount(machines([], [computer(LINKED_NAME, "running")], { own: INSTALLED, linked: INSTALLED }), undefined, [linkedNode()])
  await act(async () => store.setState({ nodeListing: listing(linkedNode(undefined, { online: false })) }))
  await settled()
  const offline = sections()[1]!
  expect(offline.dataset.offline).toBe("true")
  expect(testId("computers-offline", offline)!.textContent).toBe(OFFLINE_LISTED)
  expect(rowsIn(offline)).toEqual([LINKED_NAME])
  expect(["computer-stop", "computer-open-terminal", "computer-open-desktop", "computer-start", "computer-menu"].map((id) => testId(id, offline))).toEqual([null, null, null, null, null])
})

test("a machine offline since before the page listed it says so, and the page never asks it", async () => {
  const { read } = await mount(machines([], [], { own: INSTALLED, linked: INSTALLED }), undefined, [linkedNode(undefined, { online: false })])
  expect(testId("computers-offline", sections()[1]!)!.textContent).toBe(OFFLINE_UNLISTED)
  expect(read.filter((path) => path.startsWith(LINKED_LIST))).toEqual([])
})

/** Sets `input`'s value as typing does. */
function type(input: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
  input.dispatchEvent(new Event("input", { bubbles: true }))
}

test("a computer is created on the only machine with its kernel installed", async () => {
  const { sent } = await mount(machines([], [], { own: MISSING, linked: INSTALLED }), "/hub/computers?create=true", [linkedNode()])
  expect(testId("computer-create-machine")).toBeNull()
  await act(async () => type(testId("computer-create-reference") as HTMLInputElement, LINKED_IMAGE))
  await act(async () => type(testId("computer-create-name") as HTMLInputElement, LINKED_NAME))
  await act(async () => testId("computer-create-submit")!.click())
  await settled()
  expect(sent).toEqual([{ path: LINKED_LIST, method: "POST", body: { name: LINKED_NAME, image: LINKED_IMAGE } }])
})

function within(parent: HTMLElement, text: string): HTMLElement {
  return [...parent.querySelectorAll<HTMLElement>("button")].find((button) => button.textContent === text)!
}
