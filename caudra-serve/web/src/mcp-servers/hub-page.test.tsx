import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { MOVED, movedNodes, THIS_HUB } from "#web/hub-provider-accounts/manage-nodes"
import { HubMcpPage } from "#web/mcp-servers/hub-page"
import { HUB_ASSIGNMENTS_PATH, type AssignmentsReply } from "@/hub-provider-accounts/api"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { FLEET_MCP_PATH, MCP_AUTH_OPERATION, MCP_READ_OPERATION, MCP_WRITE_OPERATION, mcpPath, serverPath, type FleetMcpServer, type McpReply } from "@/mcp-servers/api"
import { DEFAULT_TIMEOUT_MS } from "@/mcp-servers/form"
import { usedBy } from "@/hub-provider-accounts/text"
import { HUB_MCP_WORDS, NODES_ONLY, REFUSED_DETAIL, SHARED_IDENTITY, SIGN_IN_AGAIN, signInOnMachine, turnedText, UNLENDABLE_FALLBACK, unlendableText, unresolvedHeaders } from "@/mcp-servers/text"
import { NODES_PATH } from "@/nodes/api"
import { appRouter } from "#web/router"
import { capabilitiesPath } from "@/settings/api"
import { SPACE_ACCESS_PATH } from "@/spaces/api"
import { createAppStore, StoreContext } from "@/store"
import { TEST_SPACES } from "@/test/spaces"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const linked = (id: string, label: string) => ({
  id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const REFERENCE_URL = "{env:MANUALS_URL}"
const WRITTEN_URL = "https://manuals.example.com/mcp/v2"
const SHOWN_URL = "https://manuals.example.com/…"
const HUB_WORDS = "A header value holds a line break or a character HTTP does not carry"
const server = (extra: Partial<FleetMcpServer>): FleetMcpServer => ({
  name: "manuals", transport: "http", url: "https://manuals.example.com/mcp", auth: "oauth", allow_private: false, lendable: true, headers: [], sign_in: "signed_in", unresolved: [], nodes: [], shared_identity: false, ...extra,
})
const SERVERS: FleetMcpServer[] = [
  server({ nodes: [GPU, NAS], shared_identity: true }),
  server({ name: "tickets", sign_in: "refused" }),
  server({ name: "shell", transport: "stdio", url: undefined, auth: undefined, sign_in: undefined, lendable: false, unlendable: "stdio", reason: "the hub's words" }),
  server({ name: "keyed", auth: "headers", sign_in: undefined, lendable: false, unlendable: "header_values", reason: HUB_WORDS }),
  server({ name: "tokened", auth: "headers", sign_in: undefined, headers: ["Authorization"], unresolved: ["Authorization"] }),
]

const REVISION = "rev-1"
const REACHED = { sessions: 1, server_sets: 1 }
const OWN: McpReply = {
  revision: REVISION,
  applies: "now",
  sessions: 1,
  server_sets: 1,
  servers: [
    { name: "manuals", enabled: true, timeout: DEFAULT_TIMEOUT_MS, transport: "http", url: "https://manuals.example.com/mcp", environment: [], headers: [], sign_in: { signed_in: true }, live: { connected: 1 } },
    { name: "shell", enabled: true, timeout: DEFAULT_TIMEOUT_MS, transport: "stdio", command: ["shell-mcp"], environment: [], headers: [], live: {} },
  ],
  projects: [],
  projects_omitted: 0,
}
const EMPTY: McpReply = { ...OWN, servers: [] }
const OFF_ON_HUB: McpReply = { ...OWN, servers: [{ ...OWN.servers[0]!, enabled: false, live: {} }, OWN.servers[1]!] }
const holding = (node: string, label: string) => ({ node, label, managed: true, provider_accounts: [], endpoints: [], mcp: [{ name: "manuals" }] })
/** gpu still holds shell from when it was a remote server. */
const ASSIGNMENTS: AssignmentsReply = { revision: "3", nodes: [{ ...holding(GPU, "gpu"), mcp: [{ name: "manuals" }, { name: "shell" }] }, holding(NAS, "nas")] }
const TOGGLED = () => Response.json({ revision: "rev-2", applies: "now", ...REACHED })
const STALE_STATUS = 412

interface Sent {
  path: string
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
const card = (name: string) => document.querySelector<HTMLElement>(`[data-testid="hub-mcp-server"][data-server="${name}"]`)!
const testId = (id: string, within: ParentNode) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** Mounts the page on the hub's own servers `own` at each read, the fleet `fleet` answers at each read, or never while
 * null, and what turning manuals on or off answers. */
async function mount(own: () => McpReply = () => OWN, fleet: () => FleetMcpServer[] | null = () => SERVERS, toggled: () => Response = TOGGLED) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") sent.push({ path, method, ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null })
      if (path === FLEET_MCP_PATH) {
        const servers = fleet()
        if (servers !== null) return Response.json({ servers })
      }
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(NAS, "nas")])
      if (path === capabilitiesPath(SELF_NODE)) return Response.json({ version: 1, operations: [MCP_READ_OPERATION, MCP_WRITE_OPERATION, MCP_AUTH_OPERATION] })
      if (path === mcpPath(SELF_NODE)) return Response.json(own())
      if (path === SPACE_ACCESS_PATH) return Response.json({ blocked: {} })
      if (path === HUB_ASSIGNMENTS_PATH) return Response.json(ASSIGNMENTS)
      if (path === serverPath(SELF_NODE, "manuals") && method === "PATCH") return toggled()
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/hub/mcp"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><HubMcpPage /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, store }
}

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

test("the hub checks access by server name, including servers it only lends", async () => {
  const { sent, store } = await mount()
  await act(async () => store.setState({ spaces: TEST_SPACES }))
  expect(sent.filter(({ path }) => path === SPACE_ACCESS_PATH).map(({ body }) => body)).toEqual([
    { part: "mcp_server", items: ["manuals", "shell", "tickets", "keyed", "tokened"] },
  ])
})

test("a server lent to two nodes on one sign-in warns that every node signs in as this server", async () => {
  await mount()

  expect(testId("hub-mcp-assigned", card("manuals"))?.textContent).toBe(usedBy(true, ["gpu", "nas"]))
  expect(testId("hub-mcp-shared", card("manuals"))?.textContent).toBe(SHARED_IDENTITY)
  expect(testId("hub-mcp-shared", card("tickets"))).toBeNull()
})

test("a refused renewal asks to sign in again, and a command server says why it stays", async () => {
  await mount()

  expect(testId("hub-mcp-sign-in", card("tickets"))?.textContent).toBe(SIGN_IN_AGAIN)
  expect(testId("manage-nodes", card("tickets"))!.parentElement).toBe(testId("hub-mcp-sign-in", card("tickets"))!.parentElement)
  expect(card("tickets").textContent).toContain(REFUSED_DETAIL)
  expect(testId("hub-mcp-unlendable", card("shell"))?.textContent).toBe(unlendableText("stdio", undefined))
})

test("a server whose header values cannot be lent says so in the page's own words", async () => {
  await mount()

  const said = testId("hub-mcp-unlendable", card("keyed"))?.textContent
  expect([said === unlendableText("header_values", undefined), said === HUB_WORDS, said === UNLENDABLE_FALLBACK]).toEqual([true, false, false])
})

test("a header whose reference reads nothing on the hub is named, and the server stays lendable", async () => {
  await mount()

  expect(testId("hub-mcp-unresolved", card("tokened"))?.textContent).toBe(unresolvedHeaders(["Authorization"]))
  expect(testId("hub-mcp-unlendable", card("tokened"))).toBeNull()
  expect(testId("hub-mcp-unresolved", card("manuals"))).toBeNull()
})

test("a hub server of its own carries its switch and menu beside what the hub lends of it", async () => {
  await mount()

  expect(testId("mcp-switch", card("manuals"))?.getAttribute("aria-checked")).toBe("true")
  const actions = testId("manage-nodes", card("manuals"))!.parentElement!
  expect(actions.classList.contains("flex-wrap")).toBe(true)
  expect(testId("mcp-switch", actions)).not.toBeNull()
  expect(testId("mcp-menu", actions)).not.toBeNull()
  expect(actions.parentElement!.textContent).toContain("manuals")
  expect(testId("mcp-switch", card("shell"))).not.toBeNull()
  expect(testId("hub-mcp-unlendable", card("shell"))?.textContent).toBe(unlendableText("stdio", undefined))
  expect(testId("mcp-switch", card("tickets"))).toBeNull()
})

test("turning off a server lent to nodes turns it off for this hub at once, and nodes keep it", async () => {
  const { sent } = await mount()

  await click(testId("mcp-switch", card("manuals")))

  expect(sent).toEqual([{ path: serverPath(SELF_NODE, "manuals"), method: "PATCH", ifMatch: `"${REVISION}"`, body: { enabled: false } }])
  expect(testId("mcp-notice", document)?.textContent).toBe(turnedText("manuals", false, REACHED))
})

test("a server off for this hub and lent to nodes reads Nodes only, assigned to the nodes alone", async () => {
  await mount(() => OFF_ON_HUB)

  expect(testId("mcp-off", card("manuals"))?.textContent).toBe(NODES_ONLY)
  expect(testId("hub-mcp-assigned", card("manuals"))?.textContent).toBe(usedBy(false, ["gpu", "nas"]))
})

const hubBox = () => document.querySelector<HTMLButtonElement>('[data-testid="manage-nodes-hub"] [role="checkbox"]')!
const nodeBox = (node: string) => document.querySelector<HTMLButtonElement>(`[data-testid="manage-nodes-row"][data-node="${node}"] [role="checkbox"]`)!

test("Manage nodes lists this hub first, and clearing it turns the server off for this hub alone", async () => {
  let own = OWN
  const { sent } = await mount(() => own)
  await click(testId("manage-nodes", card("manuals")))

  expect(hubBox().getAttribute("aria-checked")).toBe("true")
  await click(hubBox())
  await click(testId("manage-nodes-review", document))
  expect(testId("manage-nodes-hub-change", document)?.textContent).toBe(HUB_MCP_WORDS.review.off)
  own = OFF_ON_HUB
  await click(testId("manage-nodes-save", document))

  expect(sent).toEqual([{ path: serverPath(SELF_NODE, "manuals"), method: "PATCH", ifMatch: `"${REVISION}"`, body: { enabled: false } }])
  const result = testId("manage-nodes-hub-result", document)
  expect([result?.getAttribute("data-outcome"), result?.textContent]).toEqual(["off", `${THIS_HUB}${HUB_MCP_WORDS.result.off}`])
})

test("select none clears this hub with the nodes", async () => {
  await mount()
  await click(testId("manage-nodes", card("manuals")))

  await click(testId("manage-nodes-all", document))

  expect([hubBox(), nodeBox(GPU), nodeBox(NAS)].map((box) => box.getAttribute("aria-checked"))).toEqual(["false", "false", "false"])
})

test("this hub's change refused as stale reads the servers again and asks again, naming this hub", async () => {
  let toggles = 0
  const { sent } = await mount(() => OWN, () => SERVERS, () => {
    toggles += 1
    return toggles === 1 ? Response.json({ error: "stale", kind: "stale_revision" }, { status: STALE_STATUS }) : TOGGLED()
  })
  await click(testId("manage-nodes", card("manuals")))
  await click(hubBox())
  await click(testId("manage-nodes-review", document))

  await click(testId("manage-nodes-save", document))

  expect(testId("manage-nodes-moved", document)?.textContent).toBe(`${MOVED} ${movedNodes([THIS_HUB])}`)
  expect(testId("manage-nodes-hub-change", document)?.textContent).toBe(HUB_MCP_WORDS.review.off)
  await click(testId("manage-nodes-save", document))
  expect(sent.map((request) => request.body)).toEqual([{ enabled: false }, { enabled: false }])
})

test("a command server lists this hub and only the nodes that still hold it, which can lose it", async () => {
  await mount()
  await click(testId("manage-nodes", card("shell")))

  expect([hubBox().disabled, nodeBox(GPU).disabled]).toEqual([false, false])
  expect(document.querySelector(`[data-testid="manage-nodes-row"][data-node="${NAS}"]`)).toBeNull()
  await click(nodeBox(GPU))
  await click(testId("manage-nodes-review", document))
  expect(testId("manage-nodes-removes", document)?.textContent).toContain("gpu")
})

test("a server whose address reads a reference says to sign in on its machine, with no Sign in here", async () => {
  const own = { ...OWN, servers: [{ ...OWN.servers[0]!, url: REFERENCE_URL, oauth: { client_id: "caudra" }, sign_in: { signed_in: false }, url_reference: true }] }
  await mount(() => own, () => [server({ url: REFERENCE_URL, sign_in: "signed_out", url_reference: true })])

  expect(testId("mcp-sign-in-on-machine", card("manuals"))?.textContent).toBe(signInOnMachine("manuals"))
  expect([testId("mcp-sign-in", card("manuals")), testId("hub-mcp-sign-in", card("manuals")), testId("hub-mcp-sign-in-on-machine", card("manuals"))]).toEqual([null, null, null])
})

test("a merged card shows the URL as the hub's mcp.toml writes it", async () => {
  await mount(() => ({ ...OWN, servers: [{ ...OWN.servers[0]!, url: SHOWN_URL }] }), () => [server({ url: WRITTEN_URL })])

  expect(testId("mcp-url-shown", card("manuals"))?.textContent).toBe(WRITTEN_URL)
})

test("a hub with no servers offers to add one where it says so", async () => {
  await mount(() => EMPTY, () => [])

  expect(testId("hub-mcp-empty", document)).not.toBeNull()
  await click(testId("mcp-add-empty", document))
  expect(testId("mcp-form", document)).not.toBeNull()
  expect((testId("mcp-add", document) as HTMLButtonElement).disabled).toBe(true)
})
