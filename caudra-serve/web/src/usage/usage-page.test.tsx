import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { NodePage } from "#web/fleet/node-pages"
import { appRouter } from "#web/router"
import { NodeUsagePage, UsagePage } from "#web/usage/usage-page"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { computersPath } from "@/computers/api"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { createAppStore, StoreContext } from "@/store"
import { USAGE_VERSION, usageMergePath, usageMergeTargetsPath, usagePath, usageSessionPath, usageSessionsPath, type SessionDetail, type UsageMergeRequest, type UsageReport } from "@/usage/api"
import { part, report, slice, TOTALS, worktreeSlice } from "@/usage/fixture"
import { OLDER_NODE, USAGE_OFFLINE } from "@/usage/fleet"
import { browserZone } from "@/usage/query"
import { ALL_WORKTREES, backedUp, CAPPED, CHART_CAPPED, coverageSummary, DELETED_COMPUTER, LOADING_SESSION, LOADING_USAGE, MAIN_CHECKOUT, merged, nestedUnder, NO_ACCOUNT, NO_BILLED_USAGE, NO_PRICED_USAGE, onNode, paidBy, PERIOD, PROJECT, removeFilter, SCALE_LABELS, SHARES_SUMMARY, TOTAL, UNKNOWN_PROVIDER_ACCOUNT, upTo, WORKTREE } from "@/usage/text"

const HUB = "home"
const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const NODE: LinkedNode = {
  id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const OFFLINE_NODE: LinkedNode = { ...NODE, id: NAS, label: "nas", online: false }
const NOT_FOUND = 404
const SERVER_ERROR = 500
const DAY = 86_400
const OPUS = "anthropic/opus"
const GPT = "openai/gpt"
const REPO = "/home/me/repo"
const LINKED = "/worktrees/feature"
const SESSION_ID = "ses_01"
const SESSION_TITLE = "Fix the parser"

const today = () => Math.floor(Date.now() / 1000 / DAY) * DAY

const answer = (cost: number, model: string, subscription = 0): UsageReport => report({
  tz: browserZone(),
  totals: { ...TOTALS, cost, subscription_cost: subscription, input: 100, cache_read: 300, priced_turns: 2 },
  previous: { ...TOTALS, cost: cost / 2 },
  breakdowns: {
    ...report().breakdowns,
    model: { rows: [slice(model, cost, { subscription_cost: subscription })], other: null },
    project: { rows: [slice(REPO, cost)], other: null },
  },
  series: { step: "day", split: "model", points: [{ start: today(), parts: { [model]: part(cost, { subscription_cost: subscription }) }, other: null }] },
  places: [{ project: REPO, worktree: REPO }],
})

const DETAIL: SessionDetail = {
  version: USAGE_VERSION, id: SESSION_ID, title: SESSION_TITLE, cwd: LINKED, project: REPO, worktree: LINKED, model: "opus", updated_at: 1_700_000_000,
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
  Reflect.deleteProperty(document, "hidden")
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** Renders `page` at `path` against a hub that lists `nodes`, or answers that status, answering each node's usage
 * from `reports`, a status for a node that refuses, once `held` settles, any other request `answerOther` answers,
 * and noting each usage read. */
async function mountAt(path: string, page: ReactNode, nodes: LinkedNode[] | number, reports: Partial<Record<NodeId, UsageReport | { version: 1 } | number>>, held?: Promise<unknown>, answerOther?: (url: string, init?: RequestInit) => Response | undefined, nodeId?: NodeId) {
  const asked: string[] = []
  const sessionsAsked: string[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const url = String(requested)
      const other = answerOther?.(url, init)
      if (other !== undefined) return other
      if (url === NODES_PATH) return typeof nodes === "number" ? new Response("failed", { status: nodes }) : Response.json(nodes)
      for (const [node, answered] of Object.entries(reports) as [NodeId, (typeof reports)[NodeId]][]) {
        if (url.startsWith(`${usagePath(node)}?`)) {
          asked.push(url)
          await held
          return typeof answered === "number" ? new Response("Not Found", { status: answered }) : Response.json(answered)
        }
        if (url.startsWith(`${usageSessionsPath(node)}?`)) {
          sessionsAsked.push(url)
          return Response.json({ version: USAGE_VERSION, sessions: node === SELF_NODE ? [{ ...DETAIL, ...DETAIL.totals }] : [] })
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
  store.setState({ info: { version: "0.3.0", pid: 1, started_at: "", ephemeral: false, name: HUB, node_id: nodeId } })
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
  return { asked, sessionsAsked, router }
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

test("computers show by name with what they spent on each machine's models, and a deleted one keeps its spend", async () => {
  const HUB_ID = testNodeId("hub")
  const spent = (computer: string, cost_micros: number, held = 0) => ({
    host: HUB_ID, computer, attempts: 3, active: 0, unresolved: held > 0 ? 1 : 0, settled: { tokens: 1200, cost_micros }, subscription_micros: 500_000, held: { tokens: 0, cost_micros: held },
  })
  const listed = { name: "dev", id: "cmp_dev", image: "dev-ubuntu", image_id: "dev-ubuntu", image_digest: null, state: "running", cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0, network: "none", project: null, created_by: "user", created_ms: 1, used_ms: 0, capabilities: { desktop: false, a11y: false, user: "ubuntu" } }
  await mountAt("/usage", <UsagePage />, [NODE], {
    [SELF_NODE]: { ...answer(2, OPUS), computers: [spent("cmp_gone", 1_500_000), spent("cmp_dev", 2_500_000, 750_000)] },
    [GPU]: { ...answer(3, GPT), computers: [spent("cmp_dev", 600_000)] },
  }, undefined, (url) => (url === computersPath(SELF_NODE) ? Response.json([listed]) : undefined), HUB_ID)
  await settled()

  const rows = [...document.querySelectorAll('[data-testid="usage-computer"]')].map((row) => row.textContent)
  expect(rows).toHaveLength(3)
  expect(rows[0]).toStartWith(`dev${paidBy(HUB)}`)
  expect(rows[0]).toContain(`$2.00$0.50${upTo("$0.75")}`)
  expect(rows[1]).toContain(DELETED_COMPUTER)
  expect(rows[2]).toContain(paidBy("gpu"))
})

test("a report without computers shows no table of them", async () => {
  await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) })
  expect(document.querySelector('[data-testid="usage-computers"]')).toBeNull()
})

test.each([
  ["/usage", "Spend", "usage-view"],
  ["/usage?view=quality", "Spend", "usage-view"],
  ["/usage?view=efficiency", "Efficiency", "efficiency-view"],
])("the view switch offers spend, speed, and efficiency, and %s shows %s", async (path, pressed, shown) => {
  await mountAt(path, <UsagePage />, [NODE], { [SELF_NODE]: answer(2, OPUS), [GPU]: answer(3, GPT) })

  const views = [...document.querySelectorAll('[aria-label="Usage view"] button')]
  expect(views.map((view) => view.textContent)).toEqual(["Spend", "Speed", "Efficiency"])
  expect(views.find((view) => view.getAttribute("data-state") === "on")?.textContent).toBe(pressed)
  expect(document.querySelector(`[data-testid="${shown}"]`)).not.toBeNull()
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

test("an endpoint row sits under the provider it counts under, and filters by the endpoint alone", async () => {
  const endpoint = "decisions:ninfer"
  const nesting = report({
    ...answer(3, OPUS),
    breakdowns: { ...answer(3, OPUS).breakdowns, provider: { rows: [{ ...slice("ninfer-4090", 3), endpoints: [slice(endpoint, 1)] }], other: null } },
    provider_names: { "ninfer-4090": "Ninfer 4090", [endpoint]: "ninfer (decision model)" },
  })
  const { router } = await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: nesting })

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-breakdown-tab-provider"]')!.dispatchEvent(new MouseEvent("mousedown", { bubbles: true })))
  const nested = document.querySelector('[data-testid="usage-breakdown-provider"] [data-testid="usage-breakdown-endpoint"]')
  expect(nested?.previousElementSibling?.textContent).toContain("Ninfer 4090")
  expect(nested?.querySelector("button")?.textContent).toBe(`ninfer (decision model)${nestedUnder("Ninfer 4090")}`)

  await act(async () => nested!.querySelector("button")!.click())
  await settled()
  expect(router.state.location.search).toMatchObject({ provider: endpoint })
})

test("a provider's usage with no account recorded has a row and a chart key of its own, alike in colour, that filter by nothing", async () => {
  const WORK = "anthropic/work"
  const NONE = "anthropic/"
  const noAccount = `Anthropic · ${NO_ACCOUNT}`
  const accounts = report({
    ...answer(3, OPUS),
    breakdowns: { ...answer(3, OPUS).breakdowns, provider_account: { rows: [slice(WORK, 2), slice(NONE, 1)], other: null } },
    series: { step: "day", split: "provider_account", points: [{ start: today(), parts: { [WORK]: part(2), [NONE]: part(1), "": part(1) }, other: null }] },
    provider_names: { anthropic: "Anthropic" },
  })
  const { router } = await mountAt("/usage?tab=provider_account&split=provider_account", <UsagePage />, [], { [SELF_NODE]: accounts })

  const rows = [...document.querySelectorAll('[data-testid="usage-breakdown-provider_account"] [data-testid="usage-breakdown-row"]')]
  const none = rows.find((row) => row.textContent?.includes(noAccount))
  expect(none).toBeDefined()
  expect(none?.querySelector("button")).toBeNull()
  expect(rows.find((row) => row.textContent?.includes("Anthropic · work"))?.querySelector("button")).not.toBeNull()
  const legend = [...document.querySelectorAll<HTMLButtonElement>('[data-testid="usage-chart-legend"] button')]
  expect(legend.map((entry) => entry.textContent)).toContain(noAccount)
  expect(legend.map((entry) => entry.textContent)).toContain(UNKNOWN_PROVIDER_ACCOUNT)
  const swatch = legend.find((entry) => entry.textContent === noAccount)?.querySelector<HTMLElement>("[aria-hidden]")
  const bar = none?.querySelector<HTMLElement>("[aria-hidden] > span")
  expect(swatch?.style.background).toBeTruthy()
  expect(swatch?.style.background).toBe(bar?.style.background)

  await act(async () => (none as HTMLElement).click())
  await settled()
  expect(router.state.location.search).not.toHaveProperty("provider_account")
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

test.each([NOT_FOUND, { version: 1 }] as const)("a node with a missing or outdated report says to update it (%j)", async (old) => {
  await mountAt(`/nodes/${GPU}/usage`, <NodePage><NodeUsagePage /></NodePage>, [NODE], { [GPU]: old })

  expect(text("usage-coverage")).toBe(OLDER_NODE)
})

test("a session in the address opens its sheet with its usage by model and by purpose", async () => {
  await mountAt(`/usage?session=${SESSION_ID}`, <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) })
  await settled()

  const sheet = text("usage-session-sheet")
  expect(sheet).not.toContain(LOADING_SESSION)
  expect(sheet).toContain(SESSION_TITLE)
  expect(sheet).toContain(REPO)
  expect(sheet).toContain("feature")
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

const shown = (testId: string) => document.querySelector(`[data-testid="${testId}"]`) !== null

test("a first load cancelled by hiding the page loads again as soon as the page shows", async () => {
  let hidden = false
  Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden })
  const toggle = (now: boolean) => act(async () => {
    hidden = now
    document.dispatchEvent(new Event("visibilitychange"))
  })
  const { promise: held, resolve: release } = Promise.withResolvers<void>()
  const { asked } = await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) }, held)
  expect(asked).toHaveLength(1)

  await toggle(true)
  await toggle(false)
  await act(async () => release())
  await settled()

  expect(asked).toHaveLength(2)
  expect(text("usage-kpi-billed-value")).toBe("$2.00")
  expect(document.body.textContent).not.toContain(LOADING_USAGE)
})

test("a node list the hub could not give is told, beside the usage the hub's own machine answered", async () => {
  await mountAt("/usage", <UsagePage />, SERVER_ERROR, { [SELF_NODE]: answer(2, OPUS) })

  expect(shown("usage-unlisted")).toBe(true)
  expect(text("usage-kpi-billed-value")).toBe("$2.00")
})

test("when no chosen machine answered, only why shows, not empty numbers", async () => {
  await mountAt("/usage", <UsagePage />, [NODE], { [SELF_NODE]: NOT_FOUND, [GPU]: NOT_FOUND })

  expect(text("usage-coverage")).toContain(OLDER_NODE)
  expect(shown("usage-kpis")).toBe(false)
  expect(shown("usage-time-chart")).toBe(false)
  expect(shown("usage-sessions")).toBe(false)
})

test("rows a node folded past its top 50 are said to count under Other", async () => {
  const folded = answer(2, OPUS)
  folded.breakdowns.model = { rows: folded.breakdowns.model.rows, other: slice("", 1) }
  folded.series.points[0]!.other = part(1)

  await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: folded })

  expect(text("usage-breakdown-capped")).toBe(CAPPED)
  expect(text("usage-chart-capped")).toBe(CHART_CAPPED)
})

test("the same path on two nodes stays two projects in the chart, each named with its node", async () => {
  const byProject = (cost: number) => ({ ...answer(cost, OPUS), series: { step: "day" as const, split: "project" as const, points: [{ start: today(), parts: { [REPO]: part(cost) }, other: null }] } })
  await mountAt("/usage?split=project", <UsagePage />, [NODE], { [SELF_NODE]: byProject(2), [GPU]: byProject(3) })

  const legend = [...document.querySelectorAll('[data-testid="usage-chart-legend"] button')]
  expect(legend.map((entry) => entry.textContent)).toEqual([onNode(REPO, "gpu"), onNode(REPO, HUB)])
})

test("a key keeps its colour when another range ranks the keys the other way", async () => {
  const byModel = (opus: number, gpt: number) => ({ ...answer(opus + gpt, OPUS), series: { step: "day" as const, split: "model" as const, points: [{ start: today(), parts: { [OPUS]: part(opus), [GPT]: part(gpt) }, other: null }] } })
  const colours = async (opus: number, gpt: number) => {
    await mountAt("/usage?split=model", <UsagePage />, [], { [SELF_NODE]: byModel(opus, gpt) })
    const legend = [...document.querySelectorAll('[data-testid="usage-chart-legend"] button')]
    const named = Object.fromEntries(legend.map((entry) => [entry.textContent, entry.querySelector("span[aria-hidden]")!.getAttribute("style")]))
    for (const root of mounted.splice(0)) act(() => root.unmount())
    document.body.replaceChildren()
    return named
  }

  const before = await colours(3, 1)
  const after = await colours(1, 3)
  expect(Object.keys(before)).toEqual([OPUS, GPT])
  expect(Object.keys(after)).toEqual([GPT, OPUS])
  expect(after).toEqual(before)
  expect(before[OPUS]).not.toBe(before[GPT])
})

test("legend entries hide and show their keys one at a time, keeping every entry listed and the address as it was", async () => {
  const { router } = await mountAt("/usage?split=node", <UsagePage />, [NODE], { [SELF_NODE]: answer(2, OPUS), [GPU]: answer(3, GPT) })
  const search = router.state.location.search
  const legend = () => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="usage-chart-legend"] button')]
  const pressed = () => legend().map((entry) => entry.getAttribute("aria-pressed"))
  const columns = () => [...document.querySelectorAll('[data-testid="usage-chart-table"] th')].map((cell) => cell.textContent)
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-chart-table-toggle"]')!.click())
  expect(columns()).toEqual([PERIOD, "gpu", HUB, TOTAL])

  await act(async () => legend()[0]!.click())
  expect(pressed()).toEqual(["false", "true"])
  expect(columns()).toEqual([PERIOD, HUB, TOTAL])
  await act(async () => legend()[1]!.click())
  expect(pressed()).toEqual(["false", "false"])
  await act(async () => legend()[0]!.click())
  expect(pressed()).toEqual(["true", "false"])
  expect(columns()).toEqual([PERIOD, "gpu", TOTAL])
  expect(router.state.location.search).toEqual(search)

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-chart-show-all"]')!.click())
  expect(pressed()).toEqual(["true", "true"])
  expect(shown("usage-chart-show-all")).toBe(false)
})

const cells = () => [...document.querySelectorAll('[data-testid="usage-chart-table"] tbody tr')].map((row) => [...row.querySelectorAll("td")].slice(1).map((cell) => cell.textContent))

test("at the 100% scale each period's visible keys add up to 100%, and a period with nothing visible has no shares", async () => {
  await mountAt("/usage?split=node&scale=share", <UsagePage />, [NODE], { [SELF_NODE]: answer(1, OPUS), [GPU]: answer(3, GPT) })
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-chart-table-toggle"]')!.click())
  const ends = () => [cells().at(0), cells().at(-1)]

  expect(ends()).toEqual([["—", "—", "$0.00"], ["75%", "25%", "$4.00"]])

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-chart-legend"] button')!.click())
  expect(ends()).toEqual([["—", "$0.00"], ["100%", "$1.00"]])
})

test("the scale toggle keeps its choice in the address without reading usage again, and Absolute is the default", async () => {
  const { asked, router } = await mountAt("/usage", <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) })
  const scale = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="usage-chart-scale"] button')].find((item) => item.textContent === label)!
  const summary = () => document.querySelector('[data-testid="usage-time-chart"] [role="img"]')?.getAttribute("aria-label") ?? ""
  expect(scale(SCALE_LABELS.amount).getAttribute("aria-checked")).toBe("true")
  expect(summary()).not.toContain(SHARES_SUMMARY)

  await act(async () => scale(SCALE_LABELS.share).click())
  await settled()
  expect(router.state.location.search).toEqual({ scale: "share" })
  expect(summary()).toContain(SHARES_SUMMARY)

  await act(async () => scale(SCALE_LABELS.amount).click())
  await settled()
  expect(router.state.location.search).toEqual({})
  expect(asked).toHaveLength(1)
})

test.each([
  ["a subscription covered every turn", { ...TOTALS, priced_turns: 1, subscription_cost: 4 }, NO_BILLED_USAGE],
  ["no turn had a price", { ...TOTALS, unpriced_turns: 1, input: 10 }, NO_PRICED_USAGE],
])("an empty chart of billed spend says why when %s", async (_, totals, said) => {
  await mountAt("/usage?payer=billed", <UsagePage />, [], { [SELF_NODE]: report({ tz: browserZone(), totals }) })

  expect(text("usage-chart-empty")).toBe(said)
})

async function openOptions(testId: string) {
  await act(async () => document.querySelector(`[data-testid="${testId}"]`)!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" })))
  return [...document.querySelectorAll<HTMLElement>('[role="option"]')]
}

async function chooseOption(options: HTMLElement[], name: string) {
  const option = options.find((shown) => shown.textContent === name)!
  await act(async () => {
    option.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, button: 0, pointerType: "mouse" }))
    option.click()
  })
  await settled()
}

test("the project picker names each node's copy of a path and picks it as a project row does", async () => {
  const { router } = await mountAt("/usage", <UsagePage />, [NODE], { [SELF_NODE]: answer(2, OPUS), [GPU]: answer(3, GPT) })
  await chooseOption(await openOptions("usage-project"), onNode(REPO, "gpu"))
  expect(router.state.location.search).toMatchObject({ project: REPO, node: [GPU] })
})

test("without a project, worktree URL fields neither filter the report nor expose a drill-down", async () => {
  const { asked } = await mountAt(`/usage?split=worktree&tab=worktree&worktree=${LINKED}`, <UsagePage />, [], { [SELF_NODE]: answer(2, OPUS) })
  expect(shown("usage-worktree")).toBe(false)
  expect(shown("usage-breakdown-tab-worktree")).toBe(false)
  expect(shown("usage-breakdown-model")).toBe(true)
  expect(asked[0]).toContain("split=model")
  expect(asked[0]).not.toContain("worktree")
  expect((await openOptions("usage-split")).map((option) => option.textContent)).not.toContain(WORKTREE)
})

test("the worktree picker drills into its project on the selected node, still offering the other worktrees; removing Project resets the drill-down", async () => {
  const gpu = answer(3, GPT)
  gpu.breakdowns.worktree.rows = [worktreeSlice(REPO, LINKED, 1)]
  gpu.places = [{ project: REPO, worktree: REPO }, { project: REPO, worktree: LINKED }, { project: "/other", worktree: "/other/checkout" }]
  const { router, asked, sessionsAsked } = await mountAt(`/usage?project=${REPO}&tab=worktree`, <UsagePage />, [NODE], { [GPU]: gpu, [SELF_NODE]: answer(2, OPUS) })
  expect(document.querySelector(`[data-testid="usage-breakdown-worktree"] [title="${LINKED}"]`)?.textContent).toBe("feature")
  const options = await openOptions("usage-worktree")
  expect(options.map((option) => option.textContent)).toEqual([ALL_WORKTREES, onNode(MAIN_CHECKOUT, "gpu"), onNode(MAIN_CHECKOUT, "home"), onNode("feature", "gpu")])
  await chooseOption(options, onNode("feature", "gpu"))
  expect(router.state.location.search).toMatchObject({ worktree: LINKED, project: REPO, node: [GPU] })
  const siblings = await openOptions("usage-worktree")
  expect(siblings.map((option) => option.textContent)).toEqual([ALL_WORKTREES, onNode(MAIN_CHECKOUT, "gpu"), onNode("feature", "gpu")])
  await chooseOption(siblings, onNode(MAIN_CHECKOUT, "gpu"))
  expect(router.state.location.search).toMatchObject({ worktree: REPO, project: REPO, node: [GPU] })
  await chooseOption(await openOptions("usage-worktree"), onNode("feature", "gpu"))
  for (const urls of [asked, sessionsAsked]) {
    const query = new URLSearchParams(urls.at(-1)!.split("?")[1])
    expect([query.get("project"), query.get("worktree")]).toEqual([REPO, LINKED])
  }
  await chooseOption(await openOptions("usage-split"), WORKTREE)
  await act(async () => document.querySelector<HTMLButtonElement>(`[aria-label="${removeFilter(PROJECT, REPO)}"]`)!.click())
  await settled()
  expect(router.state.location.search).toEqual({ node: [GPU] })
  expect(shown("usage-worktree")).toBe(false)
})

test("a row under a name its node no longer has merges into the suggested current name after a dry run", async () => {
  const OLD_ACCOUNT = "anthropic/default"
  const FROM = "anthropic:default"
  const INTO = "anthropic:anthropic"
  const BACKUP = "usage-merge.20261213T100000Z.op_1.json"
  const TABLES = [{ table: "usage_ledger", rows: 2, tokens: 400, cost: 2, turns: 2 }]
  const stale = report({
    ...answer(2, OPUS),
    breakdowns: { ...answer(2, OPUS).breakdowns, provider_account: { rows: [slice(OLD_ACCOUNT, 2)], other: null } },
    stale: { [OLD_ACCOUNT]: FROM },
  })
  const merges: UsageMergeRequest[] = []
  await mountAt("/usage?tab=provider_account", <UsagePage />, [], { [SELF_NODE]: stale }, undefined, (url, init) => {
    if (url === `${usageMergeTargetsPath(SELF_NODE)}?from=${encodeURIComponent(FROM)}`) {
      return Response.json({ version: USAGE_VERSION, from: FROM, kind: "provider account", targets: [{ name: INTO, suggested: true }] })
    }
    if (url !== usageMergePath(SELF_NODE)) return undefined
    const request = JSON.parse(String(init?.body)) as UsageMergeRequest
    merges.push(request)
    return Response.json({ version: USAGE_VERSION, dry_run: request.dry_run, from: FROM, into: request.into, model: request.model, tables: TABLES, backup: request.dry_run ? null : BACKUP })
  })

  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-merge-row"]')!.click())
  await settled()
  await settled()

  expect(text("usage-merge-plan")).toContain("usage_ledger")
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="usage-merge-submit"]')!.click())
  await settled()

  expect(merges).toEqual([{ from: FROM, into: INTO, model: null, dry_run: true }, { from: FROM, into: INTO, model: null, dry_run: false }])
  expect(text("usage-merge-result")).toContain(merged(2))
  expect(text("usage-merge-result")).toContain(backedUp(BACKUP))
})
