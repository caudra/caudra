import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { providerAccountsPath, providerAccountPoolPath, type ProviderAccounts } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubProvidersPage } from "#web/hub-provider-accounts/providers-page"
import { addsTo, ASSIGNED_KEYLESS, LEND_KEY_ON_MODELS, MOVED, movedNodes, NOT_LENDABLE, NOT_MANAGED, removesFrom, signsInAsHub, WHEN_ONLINE } from "#web/hub-provider-accounts/manage-nodes"
import { NOT_SAVED_HERE } from "@/provider-accounts/pool"
import { planOf, rowsOf, type NodeRow } from "@/headless/use-hub-assignments"
import { FLEET_HUB_PROVIDER_ACCOUNTS_PATH, FLEET_HUB_MODELS_PATH, HUB_ASSIGNMENTS_PATH, type AssignmentsReply, type FleetHubProviderAccount, type FleetHubEndpoint, type HubResource } from "@/hub-provider-accounts/api"
import { HUB_PROVIDER_ACCOUNT_WORDS, hubModelWords, LENT_IN_USE, lentOfferLabel, nodeRefused, usedBy } from "@/hub-provider-accounts/text"
import { LENT_POLL_MS, LENT_POLL_TRIES } from "@/headless/use-models"
import { classPath, modelsPath, type Endpoint, type ModelsReply } from "@/models/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const LAB = testNodeId("lab")
const DESK = testNodeId("desk")
const LENT_REFUSED = "This node's models changed since the hub read them"
const CONFLICT_STATUS = 409
const linked = (id: NodeId, label: string, online: boolean): LinkedNode => ({
  id, label, kind: "remote", online, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const NODES = [linked(GPU, "gpu", true), linked(NAS, "nas", false), linked(LAB, "lab", true), linked(DESK, "desk", true)]
const WORK = { provider: "anthropic", provider_account: "work" }
const RESOURCE: HubResource = { kind: "provider_account", ...WORK, keyless: false }
const FLEET: FleetHubProviderAccount[] = [{ ...WORK, provider_name: "Anthropic", kind: "subscription", leasable: true, nodes: [GPU], readings: [], switch_below: 5, prefer_below: 20, sharing_warning: "Sharing a subscription may break its terms." }]
const holding = (node: string, label: string, held: boolean, managed = true) => ({ node, label, managed, provider_accounts: held ? [WORK] : [], endpoints: [] })
const ASSIGNMENTS: AssignmentsReply = { revision: "3", nodes: [holding(GPU, "gpu", true), holding(NAS, "nas", false), holding(LAB, "lab", false, false)] }
const VECTORS = { class: "embeddings", name: "vectors" } as const
const MODEL: FleetHubEndpoint = { ...VECTORS, protocol: "openai", model: "nomic", keyed: true, lendable: true, nodes: [GPU] }
const MODEL_RESOURCE: HubResource = { kind: "endpoint", ...VECTORS, keyless: false }
const KEYLESS_HOLDER: AssignmentsReply = { revision: "3", nodes: [{ node: GPU, label: "gpu", managed: true, provider_accounts: [], endpoints: [{ ...VECTORS, keyless: true }] }, holding(NAS, "nas", false)] }
const STALE_STATUS = 412
const OWN_REVISION = "r1"
const OTHER_MODEL = "other"
const ownEndpoint = (name: string): Endpoint => ({ name, protocol: "openai", base_url: "http://127.0.0.1:11434/v1", model: "nomic", dimensions: null, key: "none", allow_http: true, preset: null, source: "own", problem: null })
const ownModels = (active: string | null): ModelsReply => {
  const none = { active: null, applies: "now" as const, protocols: ["openai"], endpoints: [], presets: [] }
  return { revision: OWN_REVISION, decisions: none, embeddings: { ...none, active, endpoints: [ownEndpoint(VECTORS.name), ownEndpoint(OTHER_MODEL)] } }
}
const ownProviderAccounts = (lendOnly: boolean, orderable = true, takesLendOnly = orderable): ProviderAccounts => ({
  revision: OWN_REVISION,
  across: [],
  providers: [{ ...PROVIDER, accounts: [{ ...PROVIDER.accounts[0]!, name: WORK.provider_account, orderable, lend_only: lendOnly, takes_lend_only: takesLendOnly }] }],
})
const OWN_CHANGED = () => Response.json({ revision: OWN_REVISION, applies: "now" })
const HUB_REFUSED = "The hub's accounts could not be saved."
const NODES_FAILED = "The assignments could not be saved."
const SERVER_ERROR = 500

interface Sent {
  path?: string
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

/** The hub's accounts page with `answer` behind the assignments path, and every change sent to it, with the Manage
 * nodes dialog of its first account open, or of its first model when it has `models`. `own` answers the hub's own
 * accounts list, and changes sent to it are noted with their path and answered by `ownChanged`. */
async function mount(answer: (sent: Sent) => Response, models: FleetHubEndpoint[] = [], own?: () => ProviderAccounts, ownChanged = OWN_CHANGED, ownModels?: () => ModelsReply, nodeModels?: (sent: Sent) => Response | undefined) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      if (path === NODES_PATH) return Response.json(NODES)
      const toNode = { path, method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
      const nodeAnswer = nodeModels?.(toNode)
      if (nodeAnswer !== undefined) {
        sent.push(toNode)
        return nodeAnswer
      }
      if (ownModels && path === modelsPath(SELF_NODE)) return Response.json(ownModels())
      if (ownModels && path === classPath(SELF_NODE, VECTORS.class)) {
        sent.push({ path, method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: JSON.parse(String(init?.body)) as unknown })
        return ownChanged()
      }
      if (own && path === providerAccountsPath(SELF_NODE)) return Response.json(own())
      if (own && path === providerAccountPoolPath(SELF_NODE, WORK.provider)) {
        sent.push({ path, method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: JSON.parse(String(init?.body)) as unknown })
        return ownChanged()
      }
      if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json({ provider_accounts: FLEET, refreshing: false })
      if (path === FLEET_HUB_MODELS_PATH) return Response.json({ endpoints: models })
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
  const router = appRouter(createMemoryHistory({ initialEntries: ["/hub/providers"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><HubProvidersPage /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  const card = models.length > 0 ? testId("hub-model") : testId("hub-provider-account")
  await click(card.querySelector<HTMLElement>('[data-testid="manage-nodes"]')!)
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
    : Response.json({ ...ASSIGNMENTS, revision: "4", results: [{ resource: RESOURCE, node: NAS, outcome: "assigned" }, { resource: RESOURCE, node: GPU, outcome: "refused", code: "too_many_provider_accounts" }] }))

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

test("a conflict after select all sends only what the save would have changed, never a holder taken off meanwhile", async () => {
  const taken: AssignmentsReply = { revision: "5", nodes: [holding(GPU, "gpu", false), holding(NAS, "nas", false), holding(LAB, "lab", false, false)] }
  let posts = 0
  const sent = await mount(({ method }) => {
    if (method === "GET") return Response.json(posts === 0 ? ASSIGNMENTS : taken)
    posts += 1
    return posts === 1 ? Response.json({ error: "stale", kind: "stale_revision" }, { status: STALE_STATUS }) : Response.json({ ...taken, revision: "6", results: [] })
  })
  await click(testId("manage-nodes-all"))
  await click(testId("manage-nodes-review"))
  await click(testId("manage-nodes-save"))

  expect(testId("manage-nodes-adds").textContent).toBe(`${addsTo(1)}nas${WHEN_ONLINE}`)
  await click(testId("manage-nodes-save"))

  const added = { changes: [{ resource: RESOURCE, add: [{ node: NAS }], remove: [] }] }
  expect(sent.map((request) => request.body)).toEqual([added, added])
})

test("a retry that succeeds shows every result, the earlier ones kept, though only refused ones were shown", async () => {
  let posts = 0
  await mount(({ method }) => {
    if (method === "GET") return Response.json(ASSIGNMENTS)
    posts += 1
    const results = posts === 1
      ? [{ resource: RESOURCE, node: NAS, outcome: "refused", code: "too_many_provider_accounts" }, { resource: RESOURCE, node: GPU, outcome: "removed" }]
      : [{ resource: RESOURCE, node: NAS, outcome: "assigned" }]
    return Response.json({ ...ASSIGNMENTS, revision: String(3 + posts), results })
  })
  await click(box(NAS))
  await click(box(GPU))
  await click(testId("manage-nodes-review"))
  await click(testId("manage-nodes-save"))
  await click(testId("manage-nodes-refused-only"))

  await click(testId("manage-nodes-retry"))

  const shown = [...document.querySelectorAll('[data-testid="manage-nodes-result"]')]
  expect(shown.map((result) => [result.getAttribute("data-node"), result.getAttribute("data-outcome")])).toEqual([[GPU, "removed"], [NAS, "assigned"]])
  expect(document.querySelector('[data-testid="manage-nodes-refused-only"]')).toBeNull()
})

const outcomes = () => [...document.querySelectorAll('[data-testid="manage-nodes-result"]')].map((result) => [result.getAttribute("data-node"), result.getAttribute("data-outcome")])

test("a node write that fails after this hub saved keeps what this hub did through the save that follows", async () => {
  let lendOnly = true
  let posts = 0
  const sent = await mount(({ method }) => {
    if (method === "GET") return Response.json(ASSIGNMENTS)
    posts += 1
    return posts === 1
      ? Response.json({ error: NODES_FAILED }, { status: SERVER_ERROR })
      : Response.json({ ...ASSIGNMENTS, revision: "4", results: [{ resource: RESOURCE, node: NAS, outcome: "assigned" }] })
  }, [], () => ownProviderAccounts(lendOnly))
  await click(hubBox())
  await click(box(NAS))
  await click(testId("manage-nodes-review"))
  lendOnly = false

  await click(testId("manage-nodes-save"))
  const failed = [testId("manage-nodes-save-failed").textContent, testId("manage-nodes-hub-saved").getAttribute("data-outcome")]
  await click(testId("manage-nodes-save"))

  expect(failed).toEqual([NODES_FAILED, "on"])
  expect(sent.map((request) => request.method)).toEqual(["PATCH", "POST", "POST"])
  expect([testId("manage-nodes-hub-result").getAttribute("data-outcome"), outcomes()]).toEqual(["on", [[NAS, "assigned"]]])
})

test("retrying a refused hub change keeps the outcome of each node", async () => {
  let patches = 0
  const sent = await mount(
    ({ method }) => (method === "GET" ? Response.json(ASSIGNMENTS) : Response.json({ ...ASSIGNMENTS, revision: "4", results: [{ resource: RESOURCE, node: NAS, outcome: "assigned" }] })),
    [],
    () => ownProviderAccounts(patches < 2),
    () => (++patches === 1 ? Response.json({ error: HUB_REFUSED }, { status: SERVER_ERROR }) : OWN_CHANGED()),
  )
  await click(hubBox())
  await click(box(NAS))
  await click(testId("manage-nodes-review"))
  await click(testId("manage-nodes-save"))
  const refused = [testId("manage-nodes-hub-result").getAttribute("data-outcome"), testId("manage-nodes-hub-result").textContent?.includes(HUB_REFUSED)]

  await click(testId("manage-nodes-retry"))

  expect(refused).toEqual(["refused", true])
  expect(sent.map((request) => request.method)).toEqual(["PATCH", "POST", "PATCH"])
  expect([testId("manage-nodes-hub-result").getAttribute("data-outcome"), outcomes()]).toEqual(["on", [[NAS, "assigned"]]])
})

test("a model no node may gain lists only the nodes that hold it, and says why when none does", async () => {
  await mount(() => Response.json(ASSIGNMENTS), [{ ...MODEL, lendable: false, nodes: [GPU] }])

  expect(document.querySelectorAll('[data-testid="manage-nodes-row"]')).toHaveLength(0)
  expect(testId("manage-nodes-none").textContent).toBe(NOT_LENDABLE)
})

test("a node that holds a model without its key is said to, and pointed to its Models tab to lend the key", async () => {
  await mount(({ method }) => method === "GET"
    ? Response.json(KEYLESS_HOLDER)
    : Response.json({ ...KEYLESS_HOLDER, revision: "4", results: [{ resource: MODEL_RESOURCE, node: NAS, outcome: "already_assigned", keyless: true }] }), [MODEL])

  expect(row(GPU).textContent).toContain(`${ASSIGNED_KEYLESS} ${LEND_KEY_ON_MODELS}.`)
  await click(box(NAS))
  await click(testId("manage-nodes-review"))
  await click(testId("manage-nodes-save"))

  const kept = testId("manage-nodes-kept-keyless")
  expect(kept.textContent).toBe(`${ASSIGNED_KEYLESS} ${LEND_KEY_ON_MODELS}.`)
  expect(kept.querySelector("a")?.getAttribute("href")).toBe(`/nodes/${NAS}/models`)
})

const lentModels = (active: string | null, lent: boolean): ModelsReply => {
  const none = { active: null, applies: "now" as const, protocols: ["openai"], endpoints: [], presets: [] }
  const vectors: Endpoint = { ...ownEndpoint(VECTORS.name), key: "hub", source: "hub" }
  return { revision: OWN_REVISION, decisions: none, embeddings: { ...none, active, endpoints: [ownEndpoint(OTHER_MODEL), ...(lent ? [vectors] : [])] } }
}

async function until(done: () => boolean) {
  const deadline = Date.now() + LENT_POLL_MS * (LENT_POLL_TRIES + 1)
  while (!done() && Date.now() < deadline) await settled()
}

test("lending a model offers to use it on the nodes whose class is off, uses it once each lists it, and says what each did", async () => {
  const everyNode: AssignmentsReply = { revision: "3", nodes: [holding(GPU, "gpu", false), holding(NAS, "nas", false), holding(LAB, "lab", false), holding(DESK, "desk", false)] }
  const reads = new Map<string, number>()
  const sent = await mount(({ method }) => method === "GET"
    ? Response.json(everyNode)
    : Response.json({ ...everyNode, revision: "4", results: [GPU, NAS, LAB, DESK].map((node) => ({ resource: MODEL_RESOURCE, node, outcome: "assigned" })) }), [MODEL], undefined, OWN_CHANGED, undefined, ({ path, method }) => {
    if (path === classPath(LAB, VECTORS.class)) return Response.json({ error: LENT_REFUSED }, { status: CONFLICT_STATUS })
    if (path === classPath(GPU, VECTORS.class)) return Response.json({ revision: "r2", active: VECTORS.name, active_source: "hub", applies: "now" })
    const node = [GPU, NAS, LAB, DESK].find((each) => path === modelsPath(each))
    if (node === undefined || method !== "GET") return undefined
    const read = (reads.get(node) ?? 0) + 1
    reads.set(node, read)
    if (node === DESK) return Response.json(lentModels(OTHER_MODEL, true))
    return Response.json(lentModels(null, node === LAB || read > 2))
  })
  await click(testId("manage-nodes-all"))
  await click(testId("manage-nodes-review"))
  await click(testId("manage-nodes-save"))
  await until(() => document.querySelector('[data-testid="manage-nodes-use-lent"]') !== null)

  expect(testId("manage-nodes-use-lent").textContent).toBe(lentOfferLabel(VECTORS.name, 2, VECTORS.class))
  await click(testId("manage-nodes-use-lent"))
  await until(() => document.querySelector('[data-testid="manage-nodes-lent-uses"]') !== null)

  const outcome = (node: string) => document.querySelector<HTMLElement>(`[data-testid="manage-nodes-lent-use"][data-node="${node}"]`)
  expect(outcome(GPU)?.dataset.state).toBe("used")
  expect(outcome(GPU)?.textContent).toContain(LENT_IN_USE)
  expect(outcome(LAB)?.dataset.state).toBe("refused")
  expect(outcome(LAB)?.textContent).toContain(LENT_REFUSED)
  expect(outcome(LAB)?.querySelector("a")?.getAttribute("href")).toBe(`/nodes/${LAB}/models`)
  expect(outcome(DESK)).toBeNull()
  expect(outcome(NAS)).toBeNull()
  expect(reads.get(GPU)).toBe(3)
  expect(reads.has(NAS)).toBe(false)
  const used = { method: "PUT", ifMatch: `"${OWN_REVISION}"`, body: { active: VECTORS.name, source: "hub" } }
  expect(sent.filter(({ method }) => method === "PUT")).toEqual(expect.arrayContaining([{ path: classPath(GPU, VECTORS.class), ...used }, { path: classPath(LAB, VECTORS.class), ...used }]))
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

const nodeRow = (id: NodeId, holds: boolean, keyless = false): NodeRow => ({ id, label: id, online: true, managed: true, holds, keyless })
const WIKI: HubResource = { kind: "mcp", name: "wiki", keyless: false }

test.each([
  ["a keyed holder and one added", [nodeRow(GPU, true)], { add: [nodeRow(NAS, false)], remove: [] }, WIKI, 2],
  ["a holder without the sign-in and one added", [nodeRow(GPU, true, true)], { add: [nodeRow(NAS, false)], remove: [] }, WIKI, 1],
  ["a holder taken off and one added", [nodeRow(GPU, true)], { add: [nodeRow(NAS, false)], remove: [nodeRow(GPU, true)] }, WIKI, 1],
  ["two added without the sign-in", [], { add: [nodeRow(GPU, false), nodeRow(NAS, false)], remove: [] }, { ...WIKI, keyless: true }, 0],
] as const)("only nodes that hold the account count as signing in as the hub: %s", (_, rows, plan, resource, expected) => {
  expect(signsInAsHub(rows, { add: [...plan.add], remove: [...plan.remove] }, resource)).toBe(expected)
})

test("an edit the hub now holds anyway leaves nothing to save, and a known refusal blocks the node", () => {
  const refused: AssignmentsReply = { revision: "1", nodes: [{ ...holding(NAS, "nas", false), refused: [{ slug: "anthropic", code: "slug_taken" }] }, holding(GPU, "gpu", true)] }
  const rows = rowsOf(refused, RESOURCE, () => true)

  expect(planOf(rows, new Map([[GPU, true]]))).toEqual({ add: [], remove: [] })
  expect(rows.find((shown) => shown.id === NAS)?.refused).toBe("slug_taken")
  expect(nodeRefused(RESOURCE, "slug_taken")).toBe("The node refused it: the node has a provider of its own under this name.")
})

const hubBox = () => document.querySelector<HTMLButtonElement>('[data-testid="manage-nodes-hub"] [role="checkbox"]')!

test("an account this hub only lends is unchecked on its row, and checking it saves the hub's own list at the revision read", async () => {
  let own = ownProviderAccounts(true)
  const sent = await mount(() => Response.json(ASSIGNMENTS), [], () => own)

  expect(hubBox().getAttribute("aria-checked")).toBe("false")
  await click(hubBox())
  await click(testId("manage-nodes-review"))
  expect(testId("manage-nodes-hub-change").textContent).toBe(HUB_PROVIDER_ACCOUNT_WORDS.review.on)
  own = ownProviderAccounts(false)
  await click(testId("manage-nodes-save"))

  expect(sent).toEqual([{ path: providerAccountPoolPath(SELF_NODE, WORK.provider), method: "PATCH", ifMatch: `"${OWN_REVISION}"`, body: { lend_only: { [WORK.provider_account]: false } } }])
  expect(testId("manage-nodes-hub-result").getAttribute("data-outcome")).toBe("on")
})

test.each([
  ["a key no entry names", ownProviderAccounts(false, false)],
  ["an entry that reads a variable", ownProviderAccounts(false, true, false)],
] as const)("an account caudra auth login did not save keeps this hub's row fixed, and says why: %s", async (_, own) => {
  await mount(() => Response.json(ASSIGNMENTS), [], () => own)

  expect([hubBox().getAttribute("aria-checked"), hubBox().disabled]).toEqual(["true", true])
  expect(testId("manage-nodes-hub").textContent).toContain(NOT_SAVED_HERE)
})

test.each([
  ["switches this hub's embeddings to it from another model", OTHER_MODEL, false, hubModelWords(VECTORS.class, OTHER_MODEL).review.on, { active: VECTORS.name, source: "own" }, "on"],
  ["turns this hub's embeddings off when it is the model in use", VECTORS.name, true, hubModelWords(VECTORS.class, VECTORS.name).review.off, { active: null }, "off"],
] as const)("This hub's row of a model %s, at the revision read", async (_, active, checked, review, body, outcome) => {
  let own = ownModels(active)
  const sent = await mount(() => Response.json(ASSIGNMENTS), [MODEL], undefined, OWN_CHANGED, () => own)

  expect(hubBox().getAttribute("aria-checked")).toBe(String(checked))
  await click(hubBox())
  await click(testId("manage-nodes-review"))
  expect(testId("manage-nodes-hub-change").textContent).toBe(review)
  own = ownModels(checked ? null : VECTORS.name)
  await click(testId("manage-nodes-save"))

  expect(sent).toEqual([{ path: classPath(SELF_NODE, VECTORS.class), method: "PUT", ifMatch: `"${OWN_REVISION}"`, body }])
  expect(testId("manage-nodes-hub-result").getAttribute("data-outcome")).toBe(outcome)
  expect(document.querySelector('[data-testid="hub-model-used-here"]')?.textContent).toEqual(checked ? undefined : usedBy(true, ["gpu"]))
})

test("a model the hub keeps to itself still opens Manage nodes for This hub's row", async () => {
  const reason = "its key comes from a variable"
  await mount(() => Response.json(ASSIGNMENTS), [{ ...MODEL, lendable: false, nodes: [], reason }], undefined, OWN_CHANGED, () => ownModels(VECTORS.name))

  expect([hubBox().getAttribute("aria-checked"), hubBox().disabled]).toEqual(["true", false])
  expect(testId("hub-model-used-here").textContent).toBe(usedBy(true, []))
  expect(testId("hub-model").textContent).toContain(reason)
  expect(testId("manage-nodes-none").textContent).toBe(reason)
})

test("lend only is cleared on any entry, so this hub can use one that no longer takes it again", async () => {
  await mount(() => Response.json(ASSIGNMENTS), [], () => ownProviderAccounts(true, true, false))

  expect([hubBox().getAttribute("aria-checked"), hubBox().disabled]).toEqual(["false", false])
})
