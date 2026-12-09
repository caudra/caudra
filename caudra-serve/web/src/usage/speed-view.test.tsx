import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { NodeUsagePage, UsagePage } from "#web/usage/usage-page"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { capabilitiesPath } from "@/settings/api"
import { speedPath } from "@/speed/api"
import { decisionEndpoint, speedEndpoint } from "@/speed/fixture"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const OLD = testNodeId("old")
const linked = (id: NodeId, label: string): LinkedNode => ({ id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null })
const buttons = (text: string) => [...document.querySelectorAll("button")].filter((b) => b.textContent === text)
const click = (text: string) => act(async () => buttons(text)[0]!.click())
const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
afterEach(() => { act(() => root.unmount()); document.body.replaceChildren() })

async function mount(at: string, empty = false, decisions = false) {
  const reads: string[] = []
  const deleted: string[] = []
  const store = createAppStore({
    fetch: async (req, init) => {
      const path = String(req)
      if (init?.method === "DELETE") {
        deleted.push(path)
        return Response.json({ removed: 1 })
      }
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(OLD, "old")])
      for (const id of [SELF_NODE, GPU, OLD]) {
        if (path === capabilitiesPath(id)) return Response.json({ version: 1, operations: id === OLD ? ["usage.read"] : id === GPU ? ["speed.read", "speed.reset"] : ["speed.read"] })
        if (path === speedPath(id)) {
          reads.push(path)
          const endpoint = { ...speedEndpoint, provider: id === GPU ? "local" : "cloud" }
          const endpoints = empty || (id === GPU && deleted.length) ? [] : decisions && id === GPU ? [endpoint, decisionEndpoint] : [endpoint]
          return Response.json({ version: 1, half_life_days: 14, endpoints })
        }
      }
      return new Response("Not found", { status: 404 })
    },
    storage: { getItem: () => "test-token", setItem: () => {}, removeItem: () => {} },
    route: { read: () => null, write: () => {} }, openSocket: () => new Promise(() => {}),
    newPromptId: () => crypto.randomUUID(), schedule: queueMicrotask, setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [at] }))
  await router.load()
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<RouterContextProvider router={router}><StoreContext.Provider value={store}><TooltipProvider>
    {at.startsWith("/nodes/") ? <NodeUsagePage /> : <UsagePage />}
  </TooltipProvider></StoreContext.Provider></RouterContextProvider>))
  await settle()
  return { router, reads, deleted }
}

test("switching to Speed keeps Spend filters and separates endpoints by node", async () => {
  const { router, reads } = await mount("/usage?tab=provider&range=7d")
  expect(reads).toEqual([])
  await click("Speed")
  await settle()
  expect(router.state.location.search).toMatchObject({ view: "speed", tab: "provider", range: "7d" })
  expect(document.querySelectorAll("tbody tr")).toHaveLength(2)
  expect(buttons("local/test-model")).toHaveLength(1)
  expect(buttons("cloud/test-model")).toHaveLength(1)
  expect(document.body.textContent).toContain("old: Speed estimates are not supported")
  expect(reads.sort()).toEqual([speedPath(GPU), speedPath(SELF_NODE)].sort())
  expect(buttons("Reset all")).toHaveLength(1)
})

test("the detail sheet confirms before deleting the selected endpoint on its node and refreshes the fleet", async () => {
  const { deleted } = await mount("/usage?view=speed")
  await click("local/test-model")
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Predicted vs. actual time")
  await click("View as tables")
  expect(document.querySelector('[role="dialog"] table[aria-label="Daily medians"]')?.textContent).toContain("0.75")
  await click("Reset endpoint")
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain("local/test-model")
  expect(deleted).toEqual([])
  await click("Reset")
  await settle()
  expect(deleted).toEqual([`${speedPath(GPU)}/endpoints/${speedEndpoint.id}`])
  expect(buttons("local/test-model")).toHaveLength(0)
  expect(buttons("cloud/test-model")).toHaveLength(1)
})

test("a node speed link reads only that node and explains an empty report", async () => {
  const { reads } = await mount(`/nodes/${GPU}/usage?view=speed`, true)
  expect(reads).toEqual([speedPath(GPU)])
  expect(document.body.textContent).toContain("Speeds appear after Caudra streams responses from a model")
  expect(document.body.textContent).not.toContain("not supported")
})

test("Reset all names its node, allows cancellation, and never resets another node", async () => {
  const { deleted } = await mount("/usage?view=speed")
  await click("Reset all")
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain("all endpoints on gpu")
  await click("Cancel")
  expect(deleted).toEqual([])
  await click("Reset all")
  await click("Reset")
  await settle()
  expect(deleted).toEqual([speedPath(GPU)])
  expect(buttons("cloud/test-model")).toHaveLength(1)
})

test("a decision endpoint shows latency alone, apart from the chat endpoint of its model", async () => {
  await mount(`/nodes/${GPU}/usage?view=speed`, false, true)
  const rows = [...document.querySelectorAll("tbody tr")]
  expect(rows).toHaveLength(2)
  const decision = rows.find((row) => row.textContent?.includes("Decisions"))!
  const chat = rows.find((row) => row !== decision)!
  const decode = (row: Element) => row.querySelector('[data-label="Decode (tok/s)"]')?.textContent
  expect(decode(decision)).toBe("—")
  expect(decode(chat)).not.toBe("—")
  await act(async () => decision.querySelector("button")!.click())
  const sheet = document.querySelector('[role="dialog"]')!.textContent
  expect(sheet).toContain("Latency vs prompt tokens")
  expect(sheet).not.toContain("Decode speed by context")
})
