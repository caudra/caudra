import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { accountsPath } from "@/accounts/api"
import { PROVIDER } from "@/accounts/fixture"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { NO_SUCH_NODE, NodeAccountsPage, NodeOverviewPage, NodePage } from "#web/fleet/node-pages"
import { REVOKED_ACCOUNTS } from "@/nodes/fleet"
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

const NAS: LinkedNode = { ...NODE, id: nodeIdSchema.parse("n".repeat(43)), label: "nas" }
const REVOKED: LinkedNode = { ...NODE, id: nodeIdSchema.parse("r".repeat(43)), label: "old", online: false, revoked_at: 1 }
const SERVER_ERROR = 500
const LISTING_FAILED = "listing failed"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** Lets every read the page started answer. */
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** Renders `page` at `path` against a hub that lists `nodes`, or answers `nodes` when it is a status, noting each account read. */
async function mountAt(path: string, page: ReactNode, nodes: LinkedNode[] | number = [NODE]) {
  const asked: string[] = []
  const store = createAppStore({
    fetch: async (requested) => {
      if (requested === NODES_PATH) return typeof nodes === "number" ? new Response(LISTING_FAILED, { status: nodes }) : Response.json(nodes)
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
  return { asked, router }
}

test("a node's pages name it and mark the section shown", async () => {
  await mountAt(`/nodes/${GPU}/accounts`, <NodePage>{null}</NodePage>)

  expect(document.querySelector("h1")?.textContent).toBe(NODE.label)
  const tabs = [...document.querySelectorAll<HTMLAnchorElement>('nav[aria-label="Node pages"] a')]
  expect(tabs.map((tab) => [tab.getAttribute("href"), tab.getAttribute("aria-current")])).toEqual([
    [`/nodes/${GPU}/overview`, null],
    [`/nodes/${GPU}/accounts`, "page"],
    [`/nodes/${GPU}/models`, null],
    [`/nodes/${GPU}/settings`, null],
  ])
})

test("a settings section's address marks the Settings tab", async () => {
  await mountAt(`/nodes/${GPU}/settings/ui`, <NodePage>{null}</NodePage>)

  const settings = document.querySelector<HTMLAnchorElement>('nav[aria-label="Node pages"] a[data-testid="node-section-settings"]')
  expect(settings?.getAttribute("aria-current")).toBe("page")
})

test("the keyboard lands on a node page's heading when it appears and at each section it goes on showing", async () => {
  const { router } = await mountAt(`/nodes/${GPU}/accounts`, <NodePage>{null}</NodePage>)
  const heading = document.querySelector("h1")
  expect(document.activeElement === heading).toBe(true)

  heading!.blur()
  await act(async () => router.navigate({ to: "/nodes/$node/overview", params: { node: GPU } }))

  expect(document.activeElement === document.querySelector("h1")).toBe(true)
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

test("a revoked node's accounts page says it is revoked and reads nothing", async () => {
  const { asked } = await mountAt(`/nodes/${REVOKED.id}/accounts`, <NodeAccountsPage />, [NODE, REVOKED])

  expect(asked).toEqual([])
  expect(document.querySelector('[data-testid="node-accounts-status"]')?.textContent).toBe(REVOKED_ACCOUNTS)
})

test("a node's pages say why the hub's node list failed", async () => {
  await mountAt(`/nodes/${GPU}/overview`, <NodePage>{null}</NodePage>, SERVER_ERROR)

  expect(document.querySelector('[data-testid="nodes-error"]')?.textContent).toContain(LISTING_FAILED)
})

test("a rename started on one node is dropped when the page shows another", async () => {
  const { router } = await mountAt(`/nodes/${GPU}/overview`, <NodePage><NodeOverviewPage /></NodePage>, [NODE, NAS])
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="rename-node"]')!.click())
  expect(document.querySelector<HTMLInputElement>('[data-testid="rename-node-form"] input')?.value).toBe(NODE.label)

  await act(async () => router.navigate({ to: "/nodes/$node/overview", params: { node: NAS.id } }))

  expect(document.querySelector('[data-testid="rename-node-form"]')).toBeNull()
})
