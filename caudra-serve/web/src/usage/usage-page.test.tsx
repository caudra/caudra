import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { NodePage } from "#web/fleet/node-pages"
import { appRouter } from "#web/router"
import { NodeUsagePage, UsagePage } from "#web/usage/usage-page"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { createAppStore, StoreContext } from "@/store"
import { usagePath, usageSessionPath, usageSessionsPath, type SessionDetail, type UsageReport } from "@/usage/api"
import { part, report, slice, TOTALS } from "@/usage/fixture"
import { OLDER_NODE, USAGE_OFFLINE } from "@/usage/fleet"
import { coverageSummary, LOADING_SESSION, removeFilter } from "@/usage/text"

const HUB = "home"
const GPU = nodeIdSchema.parse("g".repeat(43))
const NAS = nodeIdSchema.parse("n".repeat(43))
const NODE: LinkedNode = {
  id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const OFFLINE_NODE: LinkedNode = { ...NODE, id: NAS, label: "nas", online: false }
const NOT_FOUND = 404
const DAY = 86_400
const OPUS = "anthropic/opus"
const GPT = "openai/gpt"
const REPO = "/home/me/repo"
const SESSION_ID = "ses_01"
const SESSION_TITLE = "Fix the parser"

const answer = (cost: number, model: string, subscription = 0): UsageReport => report({
  totals: { ...TOTALS, cost, subscription_cost: subscription, input: 100, cache_read: 300, priced_turns: 2 },
  previous: { ...TOTALS, cost: cost / 2 },
  breakdowns: {
    ...report().breakdowns,
    model: { rows: [slice(model, cost, { subscription_cost: subscription })], other: null },
    project: { rows: [slice(REPO, cost)], other: null },
  },
  series: { step: "day", split: "model", points: [{ start: Math.floor(Date.now() / 1000 / DAY) * DAY, parts: { [model]: part(cost, { subscription_cost: subscription }) }, other: null }] },
})

const DETAIL: SessionDetail = {
  version: 1, id: SESSION_ID, title: SESSION_TITLE, cwd: REPO, model: "opus", updated_at: 1_700_000_000,
  totals: { input: 10, output: 5, cache_creation: 0, cache_read: 30, cost: 1.5, subscription_cost: null },
  by_model: [{ label: "claude-opus", cost: 1.5, subscription_cost: null, input: 10, output: 5, cache_creation: 0, cache_read: 30 }],
  by_purpose: [{ label: "chat", cost: 1.5, subscription_cost: null, input: 10, output: 5, cache_creation: 0, cache_read: 30 }],
  warming: [],
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** Renders `page` at `path` against a hub that lists `nodes`, answering each node's usage from `reports`, a status
 * for a node that refuses, and noting each usage read. */
async function mountAt(path: string, page: ReactNode, nodes: LinkedNode[], reports: Partial<Record<NodeId, UsageReport | number>>) {
  const asked: string[] = []
  const store = createAppStore({
    fetch: async (requested) => {
      const url = String(requested)
      if (url === NODES_PATH) return Response.json(nodes)
      for (const [node, answered] of Object.entries(reports) as [NodeId, UsageReport | number][]) {
        if (url.startsWith(`${usagePath(node)}?`)) {
          asked.push(url)
          return typeof answered === "number" ? new Response("Not Found", { status: answered }) : Response.json(answered)
        }
        if (url.startsWith(`${usageSessionsPath(node)}?`)) {
          return Response.json({ version: 1, sessions: node === SELF_NODE ? [{ id: SESSION_ID, title: SESSION_TITLE, cwd: REPO, model: "opus", updated_at: 1_700_000_000, cost: 1.5, subscription_cost: null, input: 10, output: 5, cache_creation: 0, cache_read: 30 }] : [] })
        }
        if (url === usageSessionPath(node, SESSION_ID)) return Response.json(DETAIL)
      }
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  store.setState({ info: { version: "0.3.0", pid: 1, started_at: "", ephemeral: false, name: HUB } })
  const router = appRouter(createMemoryHistory({ initialEntries: [path] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider>{page}</TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  await settled()
  return { asked, router }
}

const text = (testId: string) => document.querySelector(`[data-testid="${testId}"]`)?.textContent ?? ""

test("the server page adds up every node it reads, and says which one it left out and why", async () => {
  const { asked } = await mountAt("/usage", <UsagePage />, [NODE, OFFLINE_NODE], { [SELF_NODE]: answer(2, OPUS), [GPU]: answer(3, GPT) })

  expect(text("usage-kpi-billed-value")).toBe("$5.00")
  expect(text("usage-kpi-billed-delta")).toContain("+100%")
  expect(asked.every((url) => url.includes("step=day") && url.includes("tz="))).toBe(true)
  expect(asked).toHaveLength(2)
  expect(text("usage-coverage")).toContain(coverageSummary(2, 3))
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-coverage"] button')!.click())
  expect(text("usage-coverage")).toContain(USAGE_OFFLINE)
  const rows = [...document.querySelectorAll('[data-testid="usage-breakdown-model"] [data-testid="usage-breakdown-row"]')].map((row) => row.textContent)
  expect(rows[0]).toContain(GPT)
  expect(rows[1]).toContain(OPUS)
})

test("a breakdown row filters by its label, and its chip removes the filter", async () => {
  const { router } = await mountAt("/usage", <UsagePage />, [NODE], { [SELF_NODE]: answer(2, OPUS), [GPU]: answer(3, GPT) })

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-breakdown-model"] [data-testid="usage-breakdown-row"] button')!.click())
  await settled()
  expect(router.state.location.search).toMatchObject({ model: GPT })
  const remove = document.querySelector<HTMLButtonElement>(`[aria-label="${removeFilter("Model", GPT)}"]`)
  expect(remove).not.toBeNull()

  await act(async () => remove!.click())
  await settled()
  expect(router.state.location.search).not.toHaveProperty("model")
})

test("a project row on the server page filters by the project and its own node", async () => {
  const { router } = await mountAt("/usage", <UsagePage />, [NODE], { [SELF_NODE]: answer(2, OPUS), [GPU]: answer(3, GPT) })

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-breakdown-tab-project"]')!.dispatchEvent(new MouseEvent("mousedown", { bubbles: true })))
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-breakdown-project"] [data-testid="usage-breakdown-row"] button')!.click())
  await settled()

  expect(router.state.location.search).toMatchObject({ project: REPO, node: [GPU] })
})

test("Cost shows covered spend when the range holds no billed spend, unless the address chose a payer", async () => {
  const checked = () => document.querySelector('[data-testid="usage-payer"] [aria-checked="true"]')?.textContent
  await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: answer(0, OPUS, 4) })
  expect(checked()).toBe("Covered")

  for (const root of mounted.splice(0)) act(() => root.unmount())
  await mountAt("/usage?payer=billed", <UsagePage />, [], { [SELF_NODE]: answer(0, OPUS, 4) })
  expect(checked()).toBe("Billed")
})

test("a node too old to report usage says to update it", async () => {
  await mountAt(`/nodes/${GPU}/usage`, <NodePage><NodeUsagePage /></NodePage>, [NODE], { [GPU]: NOT_FOUND })

  expect(text("usage-coverage")).toBe(OLDER_NODE)
})

test("a session in the address opens its sheet with its usage by model and by purpose", async () => {
  await mountAt(`/usage?session=${SESSION_ID}`, <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) })
  await settled()

  const sheet = text("usage-session-sheet")
  expect(sheet).not.toContain(LOADING_SESSION)
  expect(sheet).toContain(SESSION_TITLE)
  expect(sheet).toContain("claude-opus")
  expect(sheet).toContain("chat")
  expect(document.querySelector('[data-testid="usage-open-session"]')).toBeNull()
})

test("a row of Top sessions puts its session in the address", async () => {
  const { router } = await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) })

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-session-row"] button')!.click())
  await settled()

  expect(router.state.location.search).toMatchObject({ session: SESSION_ID })
})

test("the chart's numbers show as a table on request", async () => {
  await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) })

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-chart-table-toggle"]')!.click())

  expect(text("usage-chart-table")).toContain("$2.00")
})
