import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubMcpPage } from "#web/mcp-servers/hub-page"
import { FLEET_MCP_PATH, type FleetMcpServer } from "@/mcp-servers/api"
import { assignedTo, REFUSED_DETAIL, SHARED_IDENTITY, SIGN_IN_AGAIN, UNLENDABLE_FALLBACK, unlendableText } from "@/mcp-servers/text"
import { NODES_PATH } from "@/nodes/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"

const GPU = "g".repeat(43)
const NAS = "n".repeat(43)
const linked = (id: string, label: string) => ({
  id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const HUB_WORDS = "A header value holds a line break or a character HTTP does not carry"
const server = (extra: Partial<FleetMcpServer>): FleetMcpServer => ({
  name: "manuals", transport: "http", url: "https://manuals.example.com/mcp", auth: "oauth", allow_private: false, lendable: true, headers: [], sign_in: "signed_in", nodes: [], shared_identity: false, ...extra,
})
const SERVERS: FleetMcpServer[] = [
  server({ nodes: [GPU, NAS], shared_identity: true }),
  server({ name: "tickets", sign_in: "refused" }),
  server({ name: "shell", transport: "stdio", url: undefined, auth: undefined, sign_in: undefined, lendable: false, unlendable: "stdio", reason: "the hub's words" }),
  server({ name: "keyed", auth: "headers", sign_in: undefined, lendable: false, unlendable: "header_values", reason: HUB_WORDS }),
]

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const card = (name: string) => document.querySelector<HTMLElement>(`[data-testid="hub-mcp-server"][data-server="${name}"]`)!
const testId = (id: string, within: ParentNode) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)

async function mount() {
  const store = createAppStore({
    fetch: async (requested) => {
      const path = String(requested)
      if (path === FLEET_MCP_PATH) return Response.json({ servers: SERVERS })
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(NAS, "nas")])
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
