import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubMcpPage } from "#web/mcp-servers/hub-page"
import { SELF_NODE } from "@/lib/node"
import { FLEET_MCP_PATH, MCP_AUTH_OPERATION, MCP_READ_OPERATION, MCP_WRITE_OPERATION, mcpPath, serverPath, type FleetMcpServer, type McpReply } from "@/mcp-servers/api"
import { DEFAULT_TIMEOUT_MS } from "@/mcp-servers/form"
import { assignedTo, REFUSED_DETAIL, SHARED_IDENTITY, SIGN_IN_AGAIN, signInOnMachine, TURN_OFF_WAITS, turnedText, turnOffLent, UNLENDABLE_FALLBACK, unlendableText, unresolvedHeaders } from "@/mcp-servers/text"
import { NODES_PATH } from "@/nodes/api"
import { appRouter } from "#web/router"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"

const GPU = "g".repeat(43)
const NAS = "n".repeat(43)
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

interface Sent {
  path: string
  method: string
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

/** Mounts the page on the hub's own servers `own`, and the fleet `fleet` answers at each read, or never while null. */
async function mount(own = OWN, fleet: () => FleetMcpServer[] | null = () => SERVERS) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") sent.push({ path, method, body: init?.body ? JSON.parse(String(init.body)) as unknown : null })
      if (path === FLEET_MCP_PATH) {
        const servers = fleet()
        if (servers !== null) return Response.json({ servers })
      }
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(NAS, "nas")])
      if (path === capabilitiesPath(SELF_NODE)) return Response.json({ version: 1, operations: [MCP_READ_OPERATION, MCP_WRITE_OPERATION, MCP_AUTH_OPERATION] })
      if (path === mcpPath(SELF_NODE)) return Response.json(own)
      if (path === serverPath(SELF_NODE, "manuals") && method === "PATCH") return Response.json({ revision: "rev-2", applies: "now", ...REACHED })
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
  return sent
}

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

test("a server lent to two nodes on one sign-in warns that every node signs in as this server", async () => {
  await mount()

  expect(testId("hub-mcp-assigned", card("manuals"))?.textContent).toContain(assignedTo(["gpu", "nas"]))
  expect(testId("hub-mcp-shared", card("manuals"))?.textContent).toBe(SHARED_IDENTITY)
  expect(testId("hub-mcp-shared", card("tickets"))).toBeNull()
})

test("a refused renewal asks to sign in again, and a command server says why it stays", async () => {
  await mount()

  expect(testId("hub-mcp-sign-in", card("tickets"))?.textContent).toBe(SIGN_IN_AGAIN)
  expect(card("tickets").textContent).toContain(REFUSED_DETAIL)
  expect(testId("hub-mcp-unlendable", card("shell"))?.textContent).toBe(unlendableText("stdio", undefined))
  expect(testId("manage-nodes", card("shell"))).toBeNull()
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
  expect(testId("mcp-menu", card("manuals"))).not.toBeNull()
  expect(testId("manage-nodes", card("manuals"))).not.toBeNull()
  expect(testId("mcp-switch", card("shell"))).not.toBeNull()
  expect(testId("hub-mcp-unlendable", card("shell"))?.textContent).toBe(unlendableText("stdio", undefined))
  expect(testId("mcp-switch", card("tickets"))).toBeNull()
})

test("turning off a server lent to nodes names them first, and turns it off once confirmed", async () => {
  const sent = await mount()

  await click(testId("mcp-switch", card("manuals")))
  expect(sent).toEqual([])
  expect(testId("hub-mcp-turn-off-confirm", document)?.closest("[role=alertdialog]")?.textContent).toContain(turnOffLent(["gpu", "nas"]))
  await click(testId("hub-mcp-turn-off-confirm", document))

  expect(sent).toEqual([{ path: serverPath(SELF_NODE, "manuals"), method: "PATCH", body: { enabled: false } }])
  expect(testId("mcp-notice", document)?.textContent).toBe(turnedText("manuals", false, REACHED))
})

test("a server lent to nodes stays on until the page has read which nodes they are", async () => {
  const sent = await mount(OWN, () => null)

  const switched = testId("mcp-switch", card("manuals")) as HTMLButtonElement
  expect([switched.disabled, switched.title]).toEqual([true, TURN_OFF_WAITS])
  await click(switched)
  expect(sent).toEqual([])
  expect(testId("hub-mcp-turn-off-confirm", document)).toBeNull()
})

test("a confirmation the lent nodes changed under asks again naming them, and turns off once confirmed", async () => {
  let nodes = [GPU]
  const sent = await mount(OWN, () => [server({ nodes })])

  await click(testId("mcp-switch", card("manuals")))
  nodes = [GPU, NAS]
  await click(testId("hub-mcp-refresh", document))
  await click(testId("hub-mcp-turn-off-confirm", document))

  expect(sent).toEqual([])
  expect(testId("hub-mcp-turn-off-confirm", document)?.closest("[role=alertdialog]")?.textContent).toContain(turnOffLent(["gpu", "nas"]))
  await click(testId("hub-mcp-turn-off-confirm", document))
  expect(sent).toEqual([{ path: serverPath(SELF_NODE, "manuals"), method: "PATCH", body: { enabled: false } }])
})

test("a server whose address reads a reference says to sign in on its machine, with no Sign in here", async () => {
  const own = { ...OWN, servers: [{ ...OWN.servers[0]!, url: REFERENCE_URL, oauth: { client_id: "caudra" }, sign_in: { signed_in: false }, url_reference: true }] }
  await mount(own, () => [server({ url: REFERENCE_URL, sign_in: "signed_out", url_reference: true })])

  expect(testId("mcp-sign-in-on-machine", card("manuals"))?.textContent).toBe(signInOnMachine("manuals"))
  expect([testId("mcp-sign-in", card("manuals")), testId("hub-mcp-sign-in", card("manuals")), testId("hub-mcp-sign-in-on-machine", card("manuals"))]).toEqual([null, null, null])
})

test("a merged card shows the URL as the hub's mcp.toml writes it", async () => {
  await mount({ ...OWN, servers: [{ ...OWN.servers[0]!, url: SHOWN_URL }] }, () => [server({ url: WRITTEN_URL })])

  expect(testId("mcp-url-shown", card("manuals"))?.textContent).toBe(WRITTEN_URL)
})

test("a hub with no servers offers to add one where it says so", async () => {
  await mount(EMPTY, () => [])

  expect(testId("hub-mcp-empty", document)).not.toBeNull()
  await click(testId("mcp-add-empty", document))
  expect(testId("mcp-form", document)).not.toBeNull()
  expect((testId("mcp-add", document) as HTMLButtonElement).disabled).toBe(true)
})
