import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { accountsPath } from "@/accounts/api"
import { PROVIDER } from "@/accounts/fixture"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { NO_SUCH_NODE, NodeAccountsPage, NodePage } from "#web/fleet/node-pages"
import { nodeIdSchema } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"

const HUB = "home"
const ACCOUNTS_SUFFIX = "/manage/accounts"
const GPU = nodeIdSchema.parse("g".repeat(43))
const UNKNOWN = nodeIdSchema.parse("u".repeat(43))
const NODE: LinkedNode = {
  id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** Lets every read the page started answer. */
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** Renders `page` at `path` against a hub that pairs `NODE`, noting each account read. */
async function mountAt(path: string, page: ReactNode) {
  const asked: string[] = []
  const store = createAppStore({
    fetch: async (requested) => {
      if (requested === NODES_PATH) return Response.json([NODE])
      if (!String(requested).endsWith(ACCOUNTS_SUFFIX)) return new Promise<Response>(() => undefined)
      asked.push(String(requested))
      return Response.json({ providers: [PROVIDER] })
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
  return { asked }
}

test("a node's pages name it and mark the section shown", async () => {
  await mountAt(`/nodes/${GPU}/accounts`, <NodePage>{null}</NodePage>)

  expect(document.querySelector("h1")?.textContent).toBe(NODE.label)
  const tabs = [...document.querySelectorAll<HTMLAnchorElement>('nav[aria-label="Node pages"] a')]
  expect(tabs.map((tab) => [tab.getAttribute("href"), tab.getAttribute("aria-current")])).toEqual([
    [`/nodes/${GPU}/overview`, null],
    [`/nodes/${GPU}/accounts`, "page"],
  ])
})

test("the server's own pages carry its name", async () => {
  await mountAt("/nodes/self/overview", <NodePage>{null}</NodePage>)

  expect(document.querySelector("h1")?.textContent).toBe(HUB)
})

test.each([
  ["a node this server does not pair", `/nodes/${UNKNOWN}/overview`],
  ["an address that names no node", "/nodes/not-a-node/overview"],
])("%s says so", async (_, path) => {
  await mountAt(path, <NodePage>{null}</NodePage>)

  expect(document.querySelector('[data-testid="no-such-node"]')?.textContent).toBe(NO_SUCH_NODE)
  expect(document.querySelector("h1")).toBeNull()
})

test("a node's accounts page reads that node's accounts alone", async () => {
  const { asked } = await mountAt(`/nodes/${GPU}/accounts`, <NodeAccountsPage />)

  expect(asked).toEqual([accountsPath(GPU)])
  expect(document.querySelector('[data-testid="node-accounts"]')?.textContent).toContain("5h · 88% used")
})
