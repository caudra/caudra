import { afterEach, expect, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { linkedNode, listing, LINKED } from "@/chat/machine/fixtures"
import { computersPath, type Computer } from "@/computers/api"
import { COMPUTER_STOPPED, DESKTOP_STARTING_UP, desktopFailed, machineOffline } from "@/computers/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { createAppStore, machineLabel, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { DesktopView } from "./desktop-view"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const NAME = "dev-box"
const FAILED = "its start command was killed"
const SCALE_KEY = `caudra-desktop-scale:${SELF_NODE}:${NAME}`
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  localStorage.clear()
})

function computer(state: Computer["state"], desktop?: Computer["desktop"]): Computer {
  return {
    name: NAME, id: `cmp_${NAME}`, image: "ghcr.io/caudra/computer-dev-ubuntu:latest", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0,
    network: "public", project: null, created_by: "user", created_ms: 1, used_ms: 1, capabilities: { desktop: true, a11y: false, user: "ubuntu" }, desktop,
  }
}

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** The desktop of `dev-box` on `node`, linked to `nodes`, whose server lists `listed`. It never opens a socket. */
async function mount(listed: Computer[], node: NodeId = SELF_NODE, nodes: LinkedNode[] = []) {
  const store = createAppStore({
    fetch: async (requested) => {
      const path = String(requested)
      if (path === computersPath(node)) return Response.json(listed)
      if (path === `${computersPath(node)}/runtime`) return Response.json({ installed: true, install: { state: "idle" }, failed: [] })
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  store.setState({ connection: "online", nodeListing: listing(...nodes) })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><DesktopView node={node} name={NAME} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return store
}

test.each<[string, Computer, string, string | null]>([
  ["a stopped computer offers Start", computer("stopped"), COMPUTER_STOPPED, "desktop-start"],
  ["a desktop that starts says so", computer("running", { state: "starting" }), DESKTOP_STARTING_UP, null],
  ["a computer that boots says the desktop starts", computer("starting"), DESKTOP_STARTING_UP, null],
  ["a failed desktop says why and offers its logs", computer("running", { state: "failed", reason: FAILED }), desktopFailed(FAILED), "desktop-show-logs"],
])("%s, with no strip, screen or screen tools", async (_, listed, text, action) => {
  await mount([listed])
  expect(testId("desktop-canvas-state")!.querySelector("p")!.textContent).toBe(text)
  expect(testId(action ?? "") !== null).toBe(action !== null)
  expect([testId("desktop-strip"), document.querySelector("canvas"), testId("desktop-keys")]).toEqual([null, null, null])
})

test("a computer on an offline machine names the machine", async () => {
  const store = await mount([computer("running")], LINKED, [linkedNode(undefined, { online: false })])
  expect(testId("desktop-canvas-state")!.textContent).toBe(machineOffline(machineLabel(store.getState(), LINKED)!))
})

test("1:1 shows the screen at its own size and stays chosen for the computer", async () => {
  const connect = spyOn(globalThis, "fetch").mockImplementation((() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch)
  try {
    await mount([computer("running", { state: "ready" })])
    const toggle = testId("desktop-actual-size")!
    await act(async () => toggle.click())
    expect([toggle.getAttribute("aria-pressed"), document.querySelector<HTMLElement>(".desktop-viewport")!.dataset.scale, localStorage.getItem(SCALE_KEY)]).toEqual(["true", "actual", "1:1"])

    act(() => mounted.splice(0).forEach((root) => root.unmount()))
    await mount([computer("running", { state: "ready" })])
    expect(testId("desktop-actual-size")!.getAttribute("aria-pressed")).toBe("true")
  } finally {
    connect.mockRestore()
  }
})
