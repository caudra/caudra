import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { afterEach, expect, jest, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { ChartContainer, ChartTooltipContent } from "#web/components/ui/chart"
import { appRouter } from "#web/router"
import { NodeUsagePage, UsagePage } from "#web/usage/usage-page"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { capabilitiesPath } from "@/settings/api"
import { speedEndpointPath, speedPath } from "@/speed/api"
import { decisionEndpoint, decisionPoint, speedEndpoint, speedPoint } from "@/speed/fixture"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const OLD = testNodeId("old")
const linked = (id: NodeId, label: string): LinkedNode => ({ id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null })
const buttons = (text: string) => [...document.querySelectorAll("button")].filter((b) => b.textContent === text)
const click = (text: string) => act(async () => buttons(text)[0]!.click())
const estimate = (row: Element, label: string) => {
  const cell = row.querySelector(`[data-label="${label}"]`)!
  return [cell.firstChild?.textContent, cell.querySelector('[title="80% confidence interval"]')?.textContent]
}
const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
afterEach(() => { act(() => root.unmount()); jest.useRealTimers(); document.body.replaceChildren() })

interface Scenario { points?: (typeof speedPoint)[]; empty?: boolean; decisions?: boolean; slowPeer?: boolean; detail?: "missing" | "pending" }

test("chart tooltips round both ends of a range and retain small spans and exact counts", async () => {
  root = createRoot(document.body.appendChild(document.createElement("div")))
  const layout = jest.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 320, 176))
  try {
    await act(async () => root.render(<ChartContainer config={{}}><ChartTooltipContent active payload={[
      { graphicalItemId: "range", name: "p10–p90", value: [0.1 + 0.2, 4 / 3] },
      { graphicalItemId: "span", name: "Visible span", value: 0.0001456789 },
      { graphicalItemId: "tokens", name: "Context", value: 65353 },
    ]} /></ChartContainer>))
  } finally { layout.mockRestore() }
  const text = [...document.querySelectorAll(".tabular-nums")].map((node) => node.textContent)
  expect(text).toEqual([`${(0.3).toLocaleString()}–${(1.333).toLocaleString()}`, (0.0001457).toLocaleString(undefined, { maximumFractionDigits: 7 }), (65353).toLocaleString()])
})

async function mount(at: string, scenario: Scenario = {}) {
  const reads: string[] = []
  const details: { path: string; signal?: AbortSignal | null }[] = []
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
        const endpoint = { ...speedEndpoint, provider: id === GPU ? "local" : "cloud" }
        if (path === speedPath(id)) {
          reads.push(path)
          if (scenario.slowPeer && id === GPU) return new Promise(() => {})
          const gone = deleted.includes(speedPath(id)) || deleted.includes(speedEndpointPath(id, endpoint.id)) || (scenario.detail === "missing" && details.some((d) => d.path === speedEndpointPath(id, endpoint.id)))
          const endpoints = scenario.empty || gone ? [] : scenario.decisions && id === GPU ? [endpoint, decisionEndpoint] : [endpoint]
          return Response.json({ version: 1, half_life_days: 14, endpoints })
        }
        for (const [summary, point] of [[endpoint, speedPoint], [decisionEndpoint, decisionPoint]] as const) {
          if (path !== speedEndpointPath(id, summary.id)) continue
          details.push({ path, signal: init?.signal })
          if (scenario.detail === "pending") return new Promise(() => {})
          if (scenario.detail === "missing") return new Response(null, { status: 404 })
          return Response.json({ version: 1, endpoint: summary, points: scenario.points ?? [point] })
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
  return { router, reads, deleted, details }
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

test("the sheet fetches points on open and refreshes only the reset node after confirmation", async () => {
  const { deleted, reads, details } = await mount("/usage?view=speed")
  expect(details).toEqual([])
  reads.length = 0
  await click("local/test-model")
  expect(details.map((d) => d.path)).toEqual([speedEndpointPath(GPU, speedEndpoint.id)])
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Predicted vs. actual time")
  await click("View as tables")
  expect(document.querySelector('table[aria-label="Decode speed by context"] tbody td')?.textContent).toBe(String(speedPoint.decode_context))
  expect(document.querySelector('[role="dialog"] table[aria-label="Daily medians"]')?.textContent).toContain("0.75")
  await click("Reset endpoint")
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain("local/test-model")
  expect(deleted).toEqual([])
  await click("Reset")
  await settle()
  expect(deleted).toEqual([`${speedPath(GPU)}/endpoints/${speedEndpoint.id}`])
  expect(reads).toEqual([speedPath(GPU)])
  expect(buttons("local/test-model")).toHaveLength(0)
  expect(buttons("cloud/test-model")).toHaveLength(1)
})

test("chart tables keep delivery spans, cohort counts, gaps and model uncertainty distinct", async () => {
  const points = [
    ...[1, 2, 3, 4, 5].map((ttft_s) => ({ ...speedPoint, ttft_s, visible_span_s: 0.25 })),
    { ...speedPoint, reasoning: 20, visible_span_s: 0.0001, decode_tps: 200000 },
    { ...speedPoint, reasoning: undefined, visible_span_s: null },
  ]
  const layout = jest.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 320, 176))
  try {
    await mount(`/nodes/${GPU}/usage?view=speed`, { points })
    await click("local/test-model")
    const chart = document.querySelector('section[aria-label="Decode speed by context"]')!
    expect(chart.textContent).toContain("log scale")
    expect(chart.querySelectorAll(".recharts-scatter-symbol path")).toHaveLength(points.length)
    expect(chart.innerHTML).not.toContain("NaN")
  } finally { layout.mockRestore() }
  await click("View as tables")
  const rows = (name: string) => [...document.querySelectorAll(`table[aria-label="${name}"] tbody tr`)].map((tr) => [...tr.querySelectorAll("td")].map((td) => td.textContent))
  expect(rows("Decode speed by context").slice(4, 7).map((r) => r.slice(2, 4))).toEqual([["Sustained (≥0.25 s)", "0.25"], ["Short (<0.25 s)", "0.0001"], ["Span unavailable", "—"]])
  expect(rows("Without reported reasoning")).toEqual([["0–255", "5", "3", "1.4", "4.6"]])
  for (const group of ["With reported reasoning", "Reasoning count unavailable"]) expect(rows(group)).toEqual([["0–255", "1", "—", "—", "—"]])
  expect(rows("First token: conditional model reference")[0]?.[2]).toBe("Conditional model reference")
})

test("a node speed link reads only that node and explains an empty report", async () => {
  const { reads } = await mount(`/nodes/${GPU}/usage?view=speed`, { empty: true })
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
  await mount(`/nodes/${GPU}/usage?view=speed`, { decisions: true })
  const rows = [...document.querySelectorAll("tbody tr")]
  expect(rows).toHaveLength(2)
  const decision = rows.find((row) => row.textContent?.includes("Decisions"))!
  const chat = rows.find((row) => row !== decision)!
  expect(estimate(decision, "Decode (tok/s)")).toEqual(["—", undefined])
  expect(estimate(chat, "Decode (tok/s)")).toEqual(["42", "38–47"])
  expect(estimate(chat, "Prefill (tok/s)")).toEqual(["300", "285–315"])
  expect(estimate(chat, "First token")).toEqual(["650 ms", "550–770 ms"])
  await act(async () => decision.querySelector("button")!.click())
  const sheet = document.querySelector('[role="dialog"]')!.textContent
  expect(sheet).toContain("Latency vs prompt tokens")
  expect(sheet).not.toContain("Decode speed by context")
  expect(sheet).not.toContain("Without reported reasoning")
  await click("View as tables")
  expect(document.querySelector('table[aria-label="Latency vs prompt tokens"] tbody tr')?.textContent).toBe("1000.4Measured——")
  expect(document.querySelector('table[aria-label="Daily medians"] tbody tr td:last-child')?.textContent).toBe("0.4")
})

test("the table shows confidence and per-response spread, and the sheet explains both", async () => {
  await mount(`/nodes/${GPU}/usage?view=speed`)
  const row = document.querySelector("tbody tr")!
  expect(row.querySelector('[data-label="Confidence"]')?.textContent).toBe("MeasuredHigh · 80%")
  expect(row.querySelector('[data-label="Per response"]')?.textContent).toBe("-20% to +40%")
  await click("local/test-model")
  await settle()
  const summary = document.querySelector('[role="dialog"] section[aria-label="Confidence"]')!.textContent
  expect(summary).toContain("Fitted to about 1 response.")
  expect(summary).toContain("Of the responses shown with earlier estimates, 1 of 1 fell in that range.")
  const intervals = [...document.querySelectorAll('table[aria-label="Confidence intervals"] tbody tr')].map((tr) => tr.textContent)
  expect(intervals).toEqual(["Prefill (tok/s)300285–315tight", "Decode (tok/s)4238–47moderate", "Overhead200 ms100–400 mswide", "First token650 ms550–770 msmoderate"])
})

test("a peer that never responds does not delay this node's rows or its next poll", async () => {
  const { reads } = await mount("/usage", { slowPeer: true })
  jest.useFakeTimers()
  await click("Speed")
  expect(reads).toContain(speedPath(GPU))
  expect(buttons("cloud/test-model")).toHaveLength(1)
  reads.length = 0
  await act(async () => jest.advanceTimersByTime(60_000))
  expect(reads).toEqual([speedPath(SELF_NODE)])
})

test("a removed endpoint closes the sheet and refreshes its node", async () => {
  const { reads } = await mount("/usage?view=speed", { detail: "missing" })
  reads.length = 0
  await click("local/test-model")
  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(document.body.textContent).toContain("This endpoint was reset or removed.")
  expect(buttons("local/test-model")).toHaveLength(0)
  expect(reads).toEqual([speedPath(GPU)])
})

test("closing a sheet cancels its pending points request", async () => {
  const { details } = await mount("/usage?view=speed", { detail: "pending" })
  await click("local/test-model")
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Loading measurements")
  expect(details[0]?.signal?.aborted).toBe(false)
  await click("Close")
  expect(details[0]?.signal?.aborted).toBe(true)
})
