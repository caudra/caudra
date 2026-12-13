import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { NodeUsagePage, UsagePage } from "#web/usage/usage-page"
import { efficiencyPath, type Capability, type EfficiencyTask, type JudgeSpend } from "@/efficiency/api"
import { efficiencyReport, efficiencyTask } from "@/efficiency/fixture"
import {
  API_PRICE, awaitingJudge, BY_CAPABILITY, BY_MODEL, CAPABILITY_LABELS, COVERAGE, MEASURED_CAPABILITY, INCLUDE_MIXED, mixedLeftOut, NO_MATCHING_TASKS, NO_TASKS, OPEN_SESSION, RECENT_TASKS, SIGNAL_ONLY, SIMILAR_WORK,
  METRIC_LABELS, reasoningEstimated, reasoningUnknown, UNCERTAIN,
} from "@/efficiency/text"
import { EFFICIENCY_UNSUPPORTED } from "@/headless/use-efficiency"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { capabilitiesPath } from "@/settings/api"
import type { ListedSession } from "@/sessions/api"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const OLD = testNodeId("old")
const OPUS = "anthropic/opus · high"
const SONNET = "anthropic/sonnet"
const JUDGE: JudgeSpend = { turns: 4, cost: 0.03, tokens: 5_000, unpriced: 0, awaiting: 2 }
const linked = (id: NodeId, label: string): LinkedNode => ({ id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null })
const buttons = (text: string) => [...document.querySelectorAll("button")].filter((b) => b.textContent === text)
const click = (text: string) => act(async () => buttons(text)[0]!.click())
const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const rowOf = (label: string) => [...document.querySelectorAll(`table[aria-label="${BY_MODEL}"] tbody tr`)].find((row) => row.querySelector("button")?.textContent === label)!
const cell = (label: string, column: string) => rowOf(label).querySelector(`[data-label="${column}"]`)?.firstChild?.textContent
const toggle = (name: string) => act(async () => [...document.querySelectorAll("label")].find((l) => l.textContent === name)!.querySelector<HTMLButtonElement>('[role="switch"]')!.click())
const body = () => document.body.textContent ?? ""

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
const unmount = () => { act(() => root.unmount()); document.body.replaceChildren() }
afterEach(unmount)

const sonnet = (change: Partial<EfficiencyTask> = {}): EfficiencyTask => ({ ...efficiencyTask, model: "sonnet", effort: "", ...change })

interface Scenario { tasks?: Partial<Record<NodeId, EfficiencyTask[]>>; supported?: NodeId[]; known?: string[] }

async function mount(at: string, { tasks = {}, supported = [SELF_NODE, GPU], known = [] }: Scenario = {}) {
  const reads: URL[] = []
  const store = createAppStore({
    fetch: async (req) => {
      const path = String(req)
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(OLD, "old")])
      for (const id of [SELF_NODE, GPU, OLD]) {
        if (path === capabilitiesPath(id)) return Response.json({ version: 1, operations: supported.includes(id) ? ["efficiency.read"] : ["usage.read"] })
        if (path.startsWith(`${efficiencyPath(id)}?`)) {
          reads.push(new URL(path, "http://test"))
          return Response.json(efficiencyReport(tasks[id] ?? [], { judge: JUDGE }))
        }
      }
      return new Response("Not found", { status: 404 })
    },
    storage: { getItem: () => "test-token", setItem: () => {}, removeItem: () => {} },
    route: { read: () => null, write: () => {} }, openSocket: () => new Promise(() => {}),
    newPromptId: () => crypto.randomUUID(), schedule: queueMicrotask, setTimeout: () => () => {},
  })
  store.setState({ known: Object.fromEntries(known.map((id) => [id, { id } as ListedSession])) })
  const router = appRouter(createMemoryHistory({ initialEntries: [at] }))
  await router.load()
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<RouterContextProvider router={router}><StoreContext.Provider value={store}><TooltipProvider>
    {at.startsWith("/nodes/") ? <NodeUsagePage /> : <UsagePage />}
  </TooltipProvider></StoreContext.Provider></RouterContextProvider>))
  await settle()
  return { router, reads }
}

test("switching to Efficiency keeps the range, reads main tasks from nodes that support it, and merges a model across nodes", async () => {
  const { router, reads } = await mount("/usage?range=7d", { tasks: { [SELF_NODE]: [efficiencyTask, sonnet()], [GPU]: [{ ...efficiencyTask, outcome: "abandoned" }] } })
  expect(reads).toEqual([])
  await click("Efficiency")
  await settle()
  expect(router.state.location.search).toMatchObject({ view: "efficiency", range: "7d" })
  expect(reads.map((url) => url.pathname).sort()).toEqual([efficiencyPath(GPU), efficiencyPath(SELF_NODE)].sort())
  expect(reads.every((url) => url.searchParams.get("kind") === "main" && url.searchParams.has("from"))).toBe(true)
  expect(body()).toContain(`old: ${EFFICIENCY_UNSUPPORTED}`)
  expect(cell(OPUS, "Tasks")).toBe("2")
  expect(cell(OPUS, "Success")).toBe("50%")
  expect(cell(SONNET, "Tasks")).toBe("1")
  expect(body()).toContain(`${awaitingJudge(JUDGE.awaiting * 2)}`)
  await click("Spend")
  expect(router.state.location.search).toMatchObject({ range: "7d" })
  expect(router.state.location.search).not.toHaveProperty("view")
})

test("the scope reads subagent tasks, and a project pick narrows the read", async () => {
  const { reads } = await mount(`/nodes/${GPU}/usage?view=efficiency&project=%2Fhome%2Fme%2Frepo`, { tasks: { [GPU]: [efficiencyTask] } })
  expect(reads.map((url) => [url.searchParams.get("kind"), url.searchParams.get("project")])).toEqual([["main", "/home/me/repo"]])
  reads.length = 0
  await click("Subagent tasks")
  await settle()
  expect(reads.map((url) => url.searchParams.get("kind"))).toEqual(["subagent"])
})

test("mixed tasks stay out until included, and filters that match nothing say so", async () => {
  await mount(`/nodes/${GPU}/usage?view=efficiency`, { tasks: { [GPU]: [efficiencyTask, { ...efficiencyTask, id: 2, mixed: true }] } })
  expect(cell(OPUS, "Tasks")).toBe("1")
  expect(body()).toContain(mixedLeftOut(1))
  await toggle(INCLUDE_MIXED)
  expect(cell(OPUS, "Tasks")).toBe("2")
  expect(body()).not.toContain(mixedLeftOut(1))
})

test("a node with no tasks, one with signal-only labels, and one without support each explain themselves", async () => {
  await mount(`/nodes/${GPU}/usage?view=efficiency`)
  expect(body()).toContain(NO_TASKS)
  unmount()
  await mount(`/nodes/${GPU}/usage?view=efficiency`, { tasks: { [GPU]: [{ ...efficiencyTask, outcome_source: "signal", task_type: null, size: null }] } })
  expect(body()).toContain(SIGNAL_ONLY)
  expect(body()).not.toContain(NO_MATCHING_TASKS)
  unmount()
  await mount(`/nodes/${OLD}/usage?view=efficiency`)
  expect(body()).toContain(EFFICIENCY_UNSUPPORTED)
  expect(body()).not.toContain(NO_TASKS)
})

test("on similar work compares models over the type and size pairs both cover", async () => {
  const labelled = (size: number, change: Partial<EfficiencyTask> = {}) => Array.from({ length: 3 }, () => ({ ...efficiencyTask, size, ...change }))
  await mount(`/nodes/${GPU}/usage?view=efficiency`, { tasks: { [GPU]: [...labelled(3), ...labelled(5), ...labelled(3, { model: "sonnet", effort: "", subscription: true })] } })
  expect(rowOf(SONNET).textContent).toContain(API_PRICE)
  await toggle(SIMILAR_WORK)
  expect(cell(OPUS, COVERAGE)).toBe("50%")
  expect(cell(SONNET, COVERAGE)).toBe("100%")
})

test("a model's sheet shows its distributions and recent tasks, marks uncertain labels, and opens a listed session", async () => {
  const listed = "ses_listed"
  const { router } = await mount(`/nodes/${GPU}/usage?view=efficiency`, { tasks: { [GPU]: [{ ...efficiencyTask, session_id: listed, uncertain: true }, { ...efficiencyTask, id: 2, session_id: "ses_other" }] }, known: [listed] })
  await click(OPUS)
  const sheet = document.querySelector('[role="dialog"]')!
  expect(sheet.querySelector('table[aria-label="Per task"] tbody tr th')?.textContent).toBe("Turns")
  const recent = sheet.querySelectorAll(`table[aria-label="${RECENT_TASKS}"] tbody tr`)
  expect(recent).toHaveLength(2)
  expect(sheet.textContent).toContain(UNCERTAIN)
  expect(buttons(OPEN_SESSION)).toHaveLength(1)
  expect(sheet.textContent).toContain("ses_other")
  await click(OPEN_SESSION)
  expect(router.state.location.pathname).toBe(`/sessions/${listed}`)
})

test("a model's sheet leaves reasoning out of tasks stored before it was estimated and says which it estimated", async () => {
  const older = { ...efficiencyTask, id: 2, reasoning: 0, reasoning_estimated: null }
  await mount(`/nodes/${GPU}/usage?view=efficiency`, { tasks: { [GPU]: [{ ...efficiencyTask, reasoning_estimated: true }, older] } })
  await click(OPUS)
  const sheet = document.querySelector('[role="dialog"]')!
  const row = [...sheet.querySelectorAll('table[aria-label="Per task"] tbody tr')].find((tr) => tr.querySelector("th")?.textContent === METRIC_LABELS.reasoning)!
  expect(row.querySelector("td")?.textContent).toBe("200")
  expect(sheet.textContent).toContain(reasoningEstimated(1))
  expect(sheet.textContent).toContain(reasoningUnknown(1))
})

test("a model's sheet shows success and cost per success by capability, and says when a capability comes from measurements", async () => {
  const unsure = { long_context: null, recall: null, multi_step: null, tool_use: null, writing: null, code_changes: null }
  await mount(`/nodes/${GPU}/usage?view=efficiency`, {
    tasks: { [GPU]: [efficiencyTask, { ...efficiencyTask, id: 2, capabilities: unsure, wrote_files: false }, { ...efficiencyTask, id: 3, capabilities: unsure, outcome: "abandoned" }] },
  })
  await click(OPUS)
  const sheet = document.querySelector('[role="dialog"]')!
  const rows = [...sheet.querySelectorAll(`table[aria-label="${BY_CAPABILITY}"] tbody tr`)]
  const row = (capability: Capability) => [...rows.find((tr) => tr.querySelector("th")?.textContent === CAPABILITY_LABELS[capability])!.querySelectorAll("td")].map((td) => td.textContent)
  expect(row("code_changes")[0]).toBe("2")
  expect(row("code_changes")[3]).toBe("0")
  expect(row("multi_step")[0]).toBe("1")
  expect(row("multi_step")[3]).toBe("2")
  expect(sheet.textContent).toContain(MEASURED_CAPABILITY.code_changes!)
  expect(sheet.textContent).toContain(MEASURED_CAPABILITY.long_context!)
})
