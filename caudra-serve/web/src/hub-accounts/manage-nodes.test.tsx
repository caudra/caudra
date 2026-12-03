import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubAccountsPage } from "#web/hub-accounts/accounts-page"
import { addsTo, MOVED, movedNodes, NOT_MANAGED, removesFrom, WHEN_ONLINE } from "#web/hub-accounts/manage-nodes"
import { planOf, rowsOf } from "@/headless/use-hub-assignments"
import { FLEET_HUB_ACCOUNTS_PATH, FLEET_HUB_MODELS_PATH, HUB_ASSIGNMENTS_PATH, type AssignmentsReply, type FleetHubAccount, type HubResource } from "@/hub-accounts/api"
import { nodeRefused } from "@/hub-accounts/text"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"

const GPU = nodeIdSchema.parse("g".repeat(43))
const NAS = nodeIdSchema.parse("n".repeat(43))
const LAB = nodeIdSchema.parse("l".repeat(43))
const linked = (id: NodeId, label: string, online: boolean): LinkedNode => ({
  id, label, kind: "remote", online, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const NODES = [linked(GPU, "gpu", true), linked(NAS, "nas", false), linked(LAB, "lab", true)]
const WORK = { provider: "anthropic", account: "work" }
const RESOURCE: HubResource = { kind: "account", ...WORK, keyless: false }
const FLEET: FleetHubAccount[] = [{ ...WORK, kind: "subscription", leasable: true, nodes: [GPU], readings: [], switch_below: 5, prefer_below: 20, sharing_warning: "Sharing a subscription may break its terms." }]
const holding = (node: string, label: string, held: boolean, managed = true) => ({ node, label, managed, accounts: held ? [WORK] : [], endpoints: [] })
const ASSIGNMENTS: AssignmentsReply = { revision: "3", nodes: [holding(GPU, "gpu", true), holding(NAS, "nas", false), holding(LAB, "lab", false, false)] }
const STALE_STATUS = 412

interface Sent {
  method: string
  ifMatch: string | null
  body: unknown
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** The hub's accounts page with `answer` behind the assignments path, and every change sent to it. */
async function mount(answer: (sent: Sent) => Response) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      if (path === NODES_PATH) return Response.json(NODES)
      if (path === FLEET_HUB_ACCOUNTS_PATH) return Response.json({ accounts: FLEET, refreshing: false })
      if (path === FLEET_HUB_MODELS_PATH) return Response.json({ endpoints: [] })
      if (path !== HUB_ASSIGNMENTS_PATH) return new Promise<Response>(() => undefined)
      const request = { method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
      if (request.method !== "GET") sent.push(request)
      return answer(request)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/hub/accounts"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><HubAccountsPage /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  await click(testId("manage-nodes"))
  return sent
}

const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)!
const row = (node: string) => document.querySelector<HTMLElement>(`[data-testid="manage-nodes-row"][data-node="${node}"]`)!
const box = (node: string) => row(node).querySelector<HTMLButtonElement>('[role="checkbox"]')!

async function click(element: HTMLElement) {
  await act(async () => element.click())
  await settled()
}

test("giving an account to an offline node reviews, saves one change at the revision read, and shows each node's outcome", async () => {
  const sent = await mount(({ method }) => method === "GET"
    ? Response.json(ASSIGNMENTS)
    : Response.json({ ...ASSIGNMENTS, revision: "4", results: [{ resource: RESOURCE, node: NAS, outcome: "assigned" }, { resource: RESOURCE, node: GPU, outcome: "refused", code: "too_many_accounts" }] }))

  expect(box(GPU).getAttribute("aria-checked")).toBe("true")
  expect(box(LAB).disabled).toBe(true)
  expect(row(LAB).textContent).toContain(NOT_MANAGED)
  await click(box(NAS))
  expect(row(NAS).textContent).toContain(WHEN_ONLINE)
  await click(testId("manage-nodes-review"))

  expect(testId("manage-nodes-adds").textContent).toContain(addsTo(1))
  expect(testId("manage-nodes-adds").textContent).toContain("nas")
  expect(testId("manage-nodes-warning")).not.toBeNull()
  await click(testId("manage-nodes-save"))

  expect(sent).toEqual([{ method: "POST", ifMatch: '"3"', body: { changes: [{ resource: RESOURCE, add: [{ node: NAS }], remove: [] }] } }])
  expect(testId("manage-nodes-summary").textContent).toBe("1 assigned, 1 refused")
  await click(testId("manage-nodes-refused-only"))
  expect([...document.querySelectorAll('[data-testid="manage-nodes-result"]')].map((result) => result.getAttribute("data-node"))).toEqual([GPU])
})

test("retrying sends only what a refused node was meant to get", async () => {
  const sent = await mount(({ method }) => method === "GET"
    ? Response.json(ASSIGNMENTS)
    : Response.json({ ...ASSIGNMENTS, revision: "4", results: [{ resource: RESOURCE, node: NAS, outcome: "refused", code: "not_managing" }] }))
  await click(box(NAS))
  await click(box(GPU))
  await click(testId("manage-nodes-review"))
  expect(testId("manage-nodes-removes").textContent).toContain(removesFrom(1))
  await click(testId("manage-nodes-save"))

  await click(testId("manage-nodes-retry"))

  expect(sent.map((request) => request.body)).toEqual([
    { changes: [{ resource: RESOURCE, add: [{ node: NAS }], remove: [{ node: GPU }] }] },
    { changes: [{ resource: RESOURCE, add: [{ node: NAS }], remove: [] }] },
  ])
})

test("a conflict reads the list again, names the nodes that moved, and saves nothing until saved again", async () => {
  const moved: AssignmentsReply = { revision: "5", nodes: [holding(GPU, "gpu", false), holding(NAS, "nas", false), holding(LAB, "lab", false, false)] }
  let posts = 0
  const sent = await mount(({ method }) => {
    if (method === "GET") return Response.json(posts === 0 ? ASSIGNMENTS : moved)
    posts += 1
    return posts === 1 ? Response.json({ error: "stale", kind: "stale_revision" }, { status: STALE_STATUS }) : Response.json({ ...moved, revision: "6", results: [] })
  })
  await click(box(NAS))
  await click(testId("manage-nodes-review"))

  await click(testId("manage-nodes-save"))

  expect(testId("manage-nodes-moved").textContent).toBe(`${MOVED} ${movedNodes(["gpu"])}`)
  expect(testId("manage-nodes-adds").textContent).toContain("nas")
  expect(testId("manage-nodes-removes")).toBeNull()
  expect(sent).toHaveLength(1)
  await click(testId("manage-nodes-save"))
  expect(sent.map((request) => request.ifMatch)).toEqual(['"3"', '"5"'])
})

test("select all chooses only the nodes matching the search that may change", async () => {
  await mount(() => Response.json(ASSIGNMENTS))
  const search = testId("manage-nodes-search") as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "a")
    search.dispatchEvent(new Event("input", { bubbles: true }))
  })

  expect(testId("manage-nodes-all").getAttribute("aria-checked")).toBe("false")
  await click(testId("manage-nodes-all"))

  expect(box(NAS).getAttribute("aria-checked")).toBe("true")
  expect(box(LAB).getAttribute("aria-checked")).toBe("false")
  expect(row(GPU)).toBeNull()
})

test("an edit the hub now holds anyway leaves nothing to save, and a known refusal blocks the node", () => {
  const refused: AssignmentsReply = { revision: "1", nodes: [{ ...holding(NAS, "nas", false), refused: [{ slug: "anthropic", code: "slug_taken" }] }, holding(GPU, "gpu", true)] }
  const rows = rowsOf(refused, RESOURCE, () => true)

  expect(planOf(rows, new Map([[GPU, true]]))).toEqual({ add: [], remove: [] })
  expect(rows.find((shown) => shown.id === NAS)?.refused).toBe("slug_taken")
  expect(nodeRefused(RESOURCE, "slug_taken")).toBe("The node refused it: the node has a provider of its own under this name.")
})
