import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { computersPath, type Computer } from "@/computers/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { closeTerminalLabel, ComputerDetailPage, DESKTOP, DESKTOP_NOT_RUNNING, DESKTOP_STARTING, DETAILS, NOT_RUNNING, noComputer } from "./computer-detail"

const LIST = computersPath()
const RUNTIME = `${LIST}/runtime`
const NAME = "dev"
const OTHER = "web"
const STOPPED = "old"
const TERMINAL_ID = 3
const OTHER_TERMINAL_ID = 4
const NOT_CLOSED = "the terminal did not close"
const DESKTOP_FAILED = "its start command was killed"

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
const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** Computer `name`'s page on a server that lists `computers` and holds a terminal in `dev` and one in `web`. */
async function mount(name: string, computers: Computer[]) {
  const store = createAppStore({
    fetch: async (requested) => {
      const path = String(requested)
      if (path === LIST) return Response.json(computers)
      if (path === RUNTIME) return Response.json({ installed: true, install: { state: "idle" } })
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const closeTerminal = mock(async (_id: number, _node?: NodeId) => NOT_CLOSED)
  store.setState({
    connection: "online",
    closeTerminal,
    terminals: [
      { id: TERMINAL_ID, cwd: "/home/ubuntu", command: null, exited: false, computer: NAME },
      { id: OTHER_TERMINAL_ID, cwd: "/", command: null, exited: false, computer: OTHER },
    ],
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/hub/computers/self/${name}`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><ComputerDetailPage node={SELF_NODE} name={name} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { closeTerminal }
}

test("a computer's page lists its own terminals, names each close button, and says why one did not close", async () => {
  const { closeTerminal } = await mount(NAME, [computer(NAME, "running")])
  const rows = [...document.querySelectorAll<HTMLElement>('[data-testid="computer-terminal"]')]
  expect(rows.map((row) => Number(row.dataset.terminal))).toEqual([TERMINAL_ID])
  expect([...document.querySelectorAll('[role="tab"]')].map((tab) => tab.textContent)).toContain(DETAILS)

  const close = testId("computer-terminal-close")!
  expect(close.getAttribute("aria-label")).toBe(closeTerminalLabel(TERMINAL_ID))
  await act(async () => close.click())

  expect(closeTerminal.mock.calls).toEqual([[TERMINAL_ID, SELF_NODE]])
  expect(testId("computer-terminal-close-failed")!.textContent).toBe(NOT_CLOSED)
})

test("a stopped computer says to start it for a terminal", async () => {
  await mount(STOPPED, [computer(STOPPED, "stopped")])
  expect(document.body.textContent).toContain(NOT_RUNNING)
  expect(testId("computer-start")).not.toBeNull()
})

test.each<[string, Computer["desktop"], string]>([
  ["unknown", undefined, "DesktopYes"],
  ["starting", { state: "starting" }, "DesktopStarting"],
  ["ready", { state: "ready" }, "DesktopReady"],
  ["failed", { state: "failed", reason: DESKTOP_FAILED }, `DesktopFailed because ${DESKTOP_FAILED}`],
])("a desktop computer's details say its desktop is %s", async (_, desktop, row) => {
  await mount(NAME, [{ ...computer(NAME, "running"), capabilities: { desktop: true, a11y: false, user: "ubuntu" }, desktop }])
  const details = [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find((tab) => tab.textContent === DETAILS)!
  await act(async () => details.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 })))
  expect(testId("computer-details")!.textContent).toContain(row)
})

const DESKTOP_CAPABLE = { desktop: true, a11y: false, user: "ubuntu" }

test.each<[string, Computer, string | null]>([
  ["a computer without a desktop has none", computer(NAME, "running"), null],
  ["a stopped computer says to start it", { ...computer(NAME, "stopped"), capabilities: DESKTOP_CAPABLE }, DESKTOP_NOT_RUNNING],
  ["a desktop that starts says so", { ...computer(NAME, "running"), capabilities: DESKTOP_CAPABLE, desktop: { state: "starting" } }, DESKTOP_STARTING],
])("the Desktop tab: %s", async (_, shown, text) => {
  await mount(NAME, [shown])
  const tab = [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find((candidate) => candidate.textContent === DESKTOP)
  expect(tab === undefined).toBe(text === null)
  if (!tab) return
  await act(async () => tab.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 })))
  expect(document.querySelector('[role="tabpanel"][data-state="active"]')!.textContent).toBe(text!)
})

test("a ready desktop shows in its tab, with a way to open it in a tab of its own", async () => {
  await mount(NAME, [{ ...computer(NAME, "running"), capabilities: DESKTOP_CAPABLE, desktop: { state: "ready" } }])
  const tab = [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find((candidate) => candidate.textContent === DESKTOP)!
  await act(async () => tab.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 })))
  expect(testId("computer-desktop-open")).not.toBeNull()
})

test("a computer the server does not list says so", async () => {
  await mount(NAME, [computer(OTHER, "running")])
  expect(testId("computer-missing")!.textContent).toBe(noComputer(NAME))
})
