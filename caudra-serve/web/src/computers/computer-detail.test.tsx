import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { GroupId } from "@/center/model"
import { linkedNode, listing, LINKED } from "@/chat/machine/fixtures"
import { ADMIN_RESTRICTED, ADMIN_RESTRICTED_PILL, FROM_VERSION } from "@/computers/admin"
import { computersPath, type Computer } from "@/computers/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { closeTerminalLabel, ComputerDetailPage, DESKTOP, DESKTOP_NOT_RUNNING, DESKTOP_STARTING, DETAILS, NOT_RUNNING, noComputer, OFFLINE_DETAIL, OFFLINE_UNLISTED_DETAIL } from "./computer-detail"

const LIST = computersPath()
const RUNTIME = `${LIST}/runtime`
const NAME = "dev"
const OTHER = "web"
const STOPPED = "old"
const TERMINAL_ID = 3
const OTHER_TERMINAL_ID = 4
const NOT_CLOSED = "the terminal did not close"
const DESKTOP_FAILED = "its start command was killed"
const LINKED_LIST = computersPath(LINKED)
const IDLE = "idle"
const NOT_OPENED = "the computer runs no terminals yet"
const ACTIONS = ["computer-start", "computer-stop", "computer-menu", "computer-open-terminal", "computer-open-desktop"]

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function computer(name: string, state: Computer["state"]): Computer {
  return {
    name, id: `cmp_${name}`, image: "ghcr.io/caudra/computer-dev-ubuntu:latest", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0,
    network: "public", project: null, created_by: "user", created_ms: 1, used_ms: Date.now(), capabilities: { desktop: false, a11y: false, user: "ubuntu" },
  }
}

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** Computer `name`'s page on `node`, linked to `nodes`, whose server lists `computers` and holds a terminal in `dev` and
 * one in `web`. */
async function mount(name: string, computers: Computer[], node: NodeId = SELF_NODE, nodes: LinkedNode[] = []) {
  const read: string[] = []
  const sent: { path: string; body: unknown }[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      read.push(path)
      if (init?.method === "POST") {
        sent.push({ path, body: JSON.parse(String(init.body)) })
        return Response.json({ computer: computers[0] })
      }
      if (path === LIST || path === LINKED_LIST) return Response.json(computers)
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
    nodeListing: listing(...nodes),
    closeTerminal,
    terminals: [
      { id: TERMINAL_ID, cwd: "/home/ubuntu", command: null, exited: false, computer: NAME },
      { id: OTHER_TERMINAL_ID, cwd: "/", command: null, exited: false, computer: OTHER },
    ],
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/hub/computers/${node}/${name}`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><ComputerDetailPage node={node} name={name} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { closeTerminal, read, sent, store }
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

test("a running computer with no terminal open offers to open one, and says why it did not", async () => {
  const { store } = await mount(IDLE, [computer(IDLE, "running")])
  const openComputerTerminal = mock(async (_node: NodeId, _name: string, _group?: GroupId) => ({ error: NOT_OPENED, reason: "failed" }))
  await act(async () => store.setState({ openComputerTerminal }))
  await act(async () => testId("computer-terminals-empty")!.click())
  expect(openComputerTerminal.mock.calls).toEqual([[SELF_NODE, IDLE, undefined]])
  expect(testId("computer-terminal-open-failed")!.textContent).toBe(NOT_OPENED)
})

test("a stopped computer says to start it for a terminal", async () => {
  await mount(STOPPED, [computer(STOPPED, "stopped")])
  expect(document.body.textContent).toContain(NOT_RUNNING)
  expect(testId("computer-start")).not.toBeNull()
})

test.each<[string, number, boolean]>([
  ["a recent use says when", Date.now(), true],
  ["an unknown use says nothing", 0, false],
])("a computer's last use: %s", async (_, used, said) => {
  await mount(NAME, [{ ...computer(NAME, "running"), used_ms: used }])
  expect(testId("computer-meta")!.querySelector("time") !== null).toBe(said)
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

test("a ready desktop shows in its tab", async () => {
  const connect = spyOn(globalThis, "fetch").mockImplementation((() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch)
  try {
    // Loaded ahead, as a lazy module that loads inside act only shows once act returns.
    await import("./desktop-view")
    await mount(NAME, [{ ...computer(NAME, "running"), capabilities: DESKTOP_CAPABLE, desktop: { state: "ready" } }])
    const tab = [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find((candidate) => candidate.textContent === DESKTOP)!
    await act(async () => tab.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 })))
    expect(document.querySelector('[role="tabpanel"][data-state="active"] [data-testid="desktop-view"]')).not.toBeNull()
  } finally {
    connect.mockRestore()
  }
})

test("a computer the server does not list says so", async () => {
  await mount(NAME, [computer(OTHER, "running")])
  expect(testId("computer-missing")!.textContent).toBe(noComputer(NAME))
})

test("a computer on a machine that went offline shows as last listed and offers nothing", async () => {
  const { store } = await mount(NAME, [computer(NAME, "running")], LINKED, [linkedNode()])
  expect(testId("computer-stop")).not.toBeNull()
  await act(async () => store.setState({ nodeListing: listing(linkedNode(undefined, { online: false })) }))

  expect(testId("computer-offline")!.textContent).toBe(OFFLINE_DETAIL)
  expect(testId("computer-details")).not.toBeNull()
  expect(ACTIONS.map(testId)).toEqual(ACTIONS.map(() => null))
  expect(document.querySelector('[role="tab"]')).toBeNull()
})

test("a computer's page opened while its machine is offline says so and never asks the machine", async () => {
  const { read } = await mount(NAME, [computer(NAME, "running")], LINKED, [linkedNode(undefined, { online: false })])
  expect(testId("computer-offline")!.textContent).toBe(OFFLINE_UNLISTED_DETAIL)
  expect(ACTIONS.map(testId)).toEqual(ACTIONS.map(() => null))
  expect(read.filter((path) => path.startsWith(LINKED_LIST))).toEqual([])
})

async function showDetails() {
  const details = [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find((tab) => tab.textContent === DETAILS)!
  await act(async () => details.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 })))
}

test("a stopped independent computer's details set its administrator access with the admin action", async () => {
  const { sent } = await mount(STOPPED, [{ ...computer(STOPPED, "stopped"), admin: "restricted" }])
  expect(testId("computer-admin-restricted")!.textContent).toBe(ADMIN_RESTRICTED_PILL)
  await showDetails()
  expect(testId("computer-admin")!.textContent).toContain(ADMIN_RESTRICTED)
  await act(async () => testId("computer-change-admin")!.click())
  expect(testId("computer-admin-submit")!.hasAttribute("disabled")).toBe(true)
  await act(async () => testId("template-choice-allowed")!.click())
  await act(async () => testId("computer-admin-submit")!.click())
  await settled()
  expect(sent).toEqual([{ path: `${LIST}/_templates`, body: { protocol: 1, action: "admin", id: `cmp_${STOPPED}`, admin: "allowed" } }])
})

test("a linked computer's details say its version sets its administrator access, and offer no change", async () => {
  const lifecycle = { kind: "linked", template: "cmp_draft", pinned: null, system: 1, boot: 1, revision: 1, pending: null, deadline_ms: null } as const
  await mount(NAME, [{ ...computer(NAME, "stopped"), admin: "restricted", lifecycle }])
  await showDetails()
  expect(testId("computer-admin")!.textContent).toBe(`${ADMIN_RESTRICTED}. ${FROM_VERSION}`)
  expect(testId("computer-change-admin")).toBeNull()
})

test("a computer from a node that does not tell its administrator access shows none", async () => {
  await mount(NAME, [computer(NAME, "stopped")])
  await showDetails()
  expect(testId("computer-details")).not.toBeNull()
  expect(testId("computer-admin")).toBeNull()
})
