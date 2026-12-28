import { afterEach, expect, jest, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { providerAccountsPath, providerAccountsRefreshPath, type ProviderAccounts } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { NO_SUCH_NODE, NodeOverviewPage, NodePage, NodeSettingsPage, NodesPage, selectedCount } from "#web/fleet/node-pages"
import { ENV_TITLE, NODE_ENV_TITLE } from "@/env/text"
import { LOADING_PROVIDER_ACCOUNTS, LOADING_SETTINGS, REVOKED_PROVIDER_ACCOUNTS, selectAll } from "@/nodes/fleet"
import { PAGE_SIZE } from "@/lib/pages"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { LIBRARY_READ_OPERATION } from "@/library/api"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { capabilitiesPath, schemaPath, settingsPath, type SettingField } from "@/settings/api"
import { USES_REFERENCE } from "@/settings/form"
import { ProvidersPage } from "#web/providers/providers-page"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"

const HUB = "home"
const PROVIDER_ACCOUNTS_SUFFIX = "/manage/provider-accounts"
const REFRESH_SUFFIX = "/manage/provider-accounts/refresh"
const ACCEPTED = 202
const READING_POLL_MS = 1_000
const MICROTASK_TURNS = 20
const FIRST_READING = "5h · 88% used"
const NEW_READING = "5h · 40% used"
const GPU = testNodeId("gpu")
const UNKNOWN = testNodeId("unknown")
const NODE: LinkedNode = {
  id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
}

const NAS: LinkedNode = { ...NODE, id: testNodeId("nas"), label: "nas" }
const REVOKED: LinkedNode = { ...NODE, id: testNodeId("revoked"), label: "old", online: false, revoked_at: 1 }
const SERVER_ERROR = 500
const LISTING_FAILED = "listing failed"
const MANY = 500
const GREETING = "ui.greeting"
const GREETING_FIELD: SettingField = {
  key: GREETING, name: "greeting", label: "Greeting", kind: "text", default: null, default_text: null, min: null, max: null, choices: [], env: null,
  env_overrides: false, description: "", secret: false, scope: "both", applies: "now",
}
const BANNER = "ui.banner"
const TITLE = "ui.title"
const plain = (value: string, locked_by: string | null = null) => ({ stored: { state: "value", value }, effective: null, source: "global", locked_by, revision: "1", applies: "now", env_invalid: false })
/** The hub's settings: a text key whose value names a variable, a locked one, and a plain one. */
const SETTINGS: Record<string, unknown> = {
  [capabilitiesPath(SELF_NODE)]: { version: 1, operations: ["settings.read", "settings.write"] },
  [schemaPath(SELF_NODE)]: {
    version: 1,
    sections: [{ id: "ui", title: "Interface", tables: [{ path: ["ui"], docs: "", fields: [GREETING_FIELD, { ...GREETING_FIELD, key: BANNER, name: "banner", label: "Banner" }, { ...GREETING_FIELD, key: TITLE, name: "title", label: "Title" }] }] }],
  },
  [settingsPath(SELF_NODE)]: {
    revision: "1", project: null,
    settings: { [GREETING]: plain("hi {env:USER}"), [BANNER]: plain("hello", "policy"), [TITLE]: plain("hello") },
  },
}
/** `count` paired nodes named in order. */
const fleet = (count: number) => Array.from({ length: count }, (_, index): LinkedNode => ({ ...NODE, id: testNodeId(String(index)), label: `node ${String(index).padStart(3, "0")}` }))

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** Lets every read the page started answer. */
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
/** Runs the promises an answer starts, for tests whose timers are fake. */
const drained = () => act(async () => { for (let turn = 0; turn < MICROTASK_TURNS; turn++) await Promise.resolve() })

/** What a node's accounts list answers each read, by its number from 1. */
type Listed = (read: number) => ProviderAccounts | Promise<ProviderAccounts>
const PROVIDER_ACCOUNTS: Listed = () => ({ providers: [PROVIDER] })

/** Renders `page` at `path` against a hub that lists `nodes`, or answers `nodes` when it is a status, noting each
 * account read and each request for new readings, which `refreshed` answers. */
async function mountAt(path: string, page: ReactNode, nodes: LinkedNode[] | number = [NODE], listed = PROVIDER_ACCOUNTS, refreshed: () => Promise<Response> = async () => new Response(null, { status: ACCEPTED }), answers: Record<string, unknown> = {}) {
  const asked: string[] = []
  const refreshes: string[] = []
  const store = createAppStore({
    fetch: async (requested) => {
      if (requested === NODES_PATH) return typeof nodes === "number" ? new Response(LISTING_FAILED, { status: nodes }) : Response.json(nodes)
      if (String(requested) in answers) return Response.json(answers[String(requested)])
      if (String(requested).endsWith(REFRESH_SUFFIX)) {
        refreshes.push(String(requested))
        return refreshed()
      }
      if (!String(requested).endsWith(PROVIDER_ACCOUNTS_SUFFIX)) return new Promise<Response>(() => undefined)
      asked.push(String(requested))
      return Response.json(await listed(asked.length))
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
  return { asked, refreshes, router }
}

test("a node's pages name it and mark the section shown", async () => {
  await mountAt(`/nodes/${GPU}/providers`, <NodePage>{null}</NodePage>, [NODE], PROVIDER_ACCOUNTS, undefined, { [capabilitiesPath(GPU)]: { version: 1, operations: [LIBRARY_READ_OPERATION] } })

  expect(document.querySelector("h1")?.textContent).toBe("Providers")
  expect(document.querySelector('[data-testid="node-picker"]')?.textContent).toContain(NODE.label)
  const tabs = [...document.querySelectorAll<HTMLAnchorElement>('nav[aria-label="Node pages"] a')]
  expect(tabs.every((tab) => tab.querySelector('svg[aria-hidden="true"]') && tab.textContent)).toBe(true)
  expect(tabs.map((tab) => [tab.getAttribute("href"), tab.getAttribute("aria-current")])).toEqual([
    [`/nodes/${GPU}/overview`, null],
    [`/nodes/${GPU}/usage`, null],
    [`/nodes/${GPU}/providers`, "page"],
    [`/nodes/${GPU}/models`, null],
    [`/nodes/${GPU}/mcp`, null],
    [`/nodes/${GPU}/env`, null],
    [`/nodes/${GPU}/library`, null],
    [`/nodes/${GPU}/settings`, null],
  ])
})

test.each([
  ["hides it elsewhere", "providers", false],
  ["keeps it on its own address", "library", true],
] as const)("a node that does not let the page read its library %s", async (_, section, shown) => {
  await mountAt(`/nodes/${GPU}/${section}`, <NodePage>{null}</NodePage>, [NODE], PROVIDER_ACCOUNTS, undefined, { [capabilitiesPath(GPU)]: { version: 1, operations: [] } })

  expect(document.querySelector('nav[aria-label="Node pages"] a[data-testid="node-section-library"]') !== null).toBe(shown)
})

test("a settings section's address marks the Settings tab", async () => {
  await mountAt(`/nodes/${GPU}/settings/ui`, <NodePage>{null}</NodePage>)

  const settings = document.querySelector<HTMLAnchorElement>('nav[aria-label="Node pages"] a[data-testid="node-section-settings"]')
  expect(settings?.getAttribute("aria-current")).toBe("page")
})

test("the keyboard lands on a node page's heading when it appears and at each section it goes on showing", async () => {
  const { router } = await mountAt(`/nodes/${GPU}/providers`, <NodePage>{null}</NodePage>)
  const heading = document.querySelector("h1")
  expect(document.activeElement === heading).toBe(true)

  heading!.blur()
  await act(async () => router.navigate({ to: "/nodes/$node/overview", params: { node: GPU } }))

  expect(document.activeElement === document.querySelector("h1")).toBe(true)
})

test.each([
  ["the server's own pages carry its name, and its variables have no secrets beside them", SELF_NODE, HUB, ENV_TITLE],
  ["a linked machine's pages carry its name, and its variables have its secrets beside them", GPU, NODE.label, NODE_ENV_TITLE],
])("%s", async (_, node, name, title) => {
  await mountAt(`/nodes/${node}/env`, <NodePage>{null}</NodePage>)

  expect(document.querySelector('[data-testid="node-picker"]')?.textContent).toContain(name)
  expect(document.querySelector("h1")?.textContent).toBe(title)
  expect(document.querySelector('[data-testid="node-section-env"]')?.textContent).toBe(title)
})

test.each([
  ["a node this server does not pair", `/nodes/${UNKNOWN}/overview`],
  ["an address that names no node", "/nodes/not-a-node/overview"],
])("%s says so", async (_, path) => {
  await mountAt(path, <NodePage>{null}</NodePage>)

  expect(document.querySelector('[data-testid="no-such-node"]')?.textContent).toBe(NO_SUCH_NODE)
  expect(document.querySelector("h1")).toBeNull()
})

test("a node's Providers page asks that node alone for new readings as it opens, then reads its accounts", async () => {
  const { asked, refreshes } = await mountAt(`/nodes/${GPU}/providers`, <ProvidersPage node={GPU} />)

  expect(refreshes).toEqual([providerAccountsRefreshPath(GPU)])
  expect(asked).toEqual([providerAccountsPath(GPU)])
  expect(document.querySelector('[data-testid="node-providers"]')?.textContent).toContain(FIRST_READING)
})

test("while the node reads its quota the page reads its accounts every second, keeping the last ones on screen", async () => {
  const fresh: ProviderAccounts = { providers: [{ ...PROVIDER, accounts: [{ ...PROVIDER.accounts[0]!, windows: [{ label: "5h", used_percent: 40, resets_at: null }] }] }] }
  let accepted = () => {}
  let answerSecond = () => {}
  const second = new Promise<void>((resolve) => { answerSecond = resolve })
  const listed: Listed = async (read) => {
    if (read === 1) return { providers: [PROVIDER], refreshing: true }
    await second
    return { ...fresh, refreshing: false }
  }
  const { asked } = await mountAt(`/nodes/${GPU}/providers`, <ProvidersPage node={GPU} />, [NODE], listed, () => new Promise((resolve) => {
    accepted = () => resolve(new Response(null, { status: ACCEPTED }))
  }))
  const shown = () => document.querySelector('[data-testid="node-providers"]')?.textContent ?? ""
  const refresh = () => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="node-providers"] button')].find((button) => button.textContent === "Refresh")!
  jest.useFakeTimers()
  accepted()
  await drained()
  expect(shown()).toContain(FIRST_READING)
  expect(refresh().disabled).toBe(true)

  await act(async () => jest.advanceTimersByTime(READING_POLL_MS))
  await drained()
  expect(asked).toHaveLength(2)
  expect(shown()).toContain(FIRST_READING)
  expect(shown()).not.toContain(LOADING_PROVIDER_ACCOUNTS)

  answerSecond()
  await drained()
  expect(shown()).toContain(NEW_READING)
  expect(refresh().disabled).toBe(false)
  await act(async () => jest.advanceTimersByTime(READING_POLL_MS * 3))
  await drained()
  expect(asked).toHaveLength(2)
})

test("a revoked node's Providers page says it is revoked and reads nothing", async () => {
  const { asked, refreshes } = await mountAt(`/nodes/${REVOKED.id}/providers`, <ProvidersPage node={REVOKED.id} />, [NODE, REVOKED])

  expect(refreshes).toEqual([])
  expect(asked).toEqual([])
  expect(document.querySelector('[data-testid="node-provider-accounts-status"]')?.textContent).toBe(REVOKED_PROVIDER_ACCOUNTS)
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

const status = () => document.querySelector('[role="status"][data-testid="settings-status"]')?.textContent

test("a deep link to a node's settings says they load while the page and the settings are on their way", async () => {
  await mountAt(`/nodes/${GPU}/settings/ui`, <NodePage><NodeSettingsPage /></NodePage>)

  expect(status()).toBe(LOADING_SETTINGS)
})

test("a key whose value names a reference says it can't be copied, and offers no copy", async () => {
  await mountAt("/nodes/self/settings/ui", <NodePage><NodeSettingsPage /></NodePage>, [NODE], PROVIDER_ACCOUNTS, undefined, SETTINGS)
  const row = document.querySelector(`[data-testid="settings-field-${GREETING}"]`)!

  expect(row.querySelector('[data-testid="settings-uncopyable"]')?.textContent).toBe(USES_REFERENCE)
  expect(row.querySelector('[data-testid="settings-apply-others"]')).toBeNull()
})

test("a locked key offers no copy, and a plain one does", async () => {
  await mountAt("/nodes/self/settings/ui", <NodePage><NodeSettingsPage /></NodePage>, [NODE], PROVIDER_ACCOUNTS, undefined, SETTINGS)
  const copy = (key: string) => document.querySelector(`[data-testid="settings-field-${key}"] [data-testid="settings-apply-others"]`)

  expect(copy(BANNER)).toBeNull()
  expect(copy(TITLE)).not.toBeNull()
})

test("many nodes show a page at a time, and Select all chooses every machine on every page", async () => {
  await mountAt("/nodes", <NodesPage />, fleet(MANY))
  const cards = () => [...document.querySelectorAll('[data-testid="node-card"]')]
  const all = document.querySelector<HTMLButtonElement>('[data-testid="nodes-select-all"]')!

  expect(cards()).toHaveLength(PAGE_SIZE)
  expect(document.querySelector('[data-testid="hub-card"]')).not.toBeNull()
  expect(document.querySelector(`label[for="${all.id}"]`)!.textContent).toBe(selectAll(MANY + 1, false))
  await act(async () => all.click())
  expect(document.querySelector('[data-testid="nodes-selection-bar"]')!.getAttribute("aria-label")).toBe(selectedCount(MANY + 1))
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="pager-next"]')!.click())

  expect(cards()[0]!.textContent).toContain("node 050")
  expect(document.querySelector('[data-testid="hub-card"]')).toBeNull()
  expect(cards().every((card) => card.querySelector('[data-testid="node-select"]')!.getAttribute("aria-checked") === "true")).toBe(true)
})
