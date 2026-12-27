import { afterEach, expect, jest, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode, StrictMode, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { LimitQuestion } from "#web/spaces/refusal-card"
import { buttonNamed, click as clickButton, saveButton, testIds } from "#web/test/spaces"
import { NO_MATCHING_MODELS } from "@/controls/model"
import { SPACE_ACCESS_PATH, SPACES_PATH } from "@/spaces/api"
import { ACCESS_FAILED, allowedIn, CHAT_MODELS_FAILED, partTitle, TRY_AGAIN } from "@/spaces/text"
import { ONLY_GENERAL, RELEASE, TEST_SPACES, WITHOUT_CLIENT, written } from "@/test/spaces"
import { HubProvidersPage, LOADING_HUB_PROVIDER_ACCOUNTS } from "#web/hub-provider-accounts/providers-page"
import { NodeHubProviderAccounts, NOT_MANAGED_NOTICE, NOT_PAIRED_NOTICE } from "#web/hub-provider-accounts/node-assignment"
import { providerAccountsPath } from "@/provider-accounts/api"
import { COPILOT_REVOKE_NOTE, HUB_READER, hubOwnProviderAccountsFailed, METHOD_LABELS, NEVER_LENT, NEVER_LENT_DETAIL, NO_READING, noteText, SIGN_IN_REFUSED, signedInAgainAs, signInAgainTitle, unlendableDetail } from "@/hub-provider-accounts/text"
import { ASSIGNMENT_SAVED, STALE_ASSIGNMENT, UPDATE_TO_SIGN_IN } from "@/headless/use-hub-provider-accounts"
import { FLEET_HUB_PROVIDER_ACCOUNTS_PATH, FLEET_HUB_MODELS_PATH, type FleetHubEndpoint, FLEET_REFRESH_PATH, HUB_PROVIDERS_PATH, hubProviderAccountsPath, LOGIN_CHOICES_PATH, loginFinishPath, loginPath, LOGINS_PATH, type FleetHubProviderAccount, type HubProviderAccountsReply, type Login, type LoginChoice } from "@/hub-provider-accounts/api"
import { signedInAs } from "#web/hub-provider-accounts/login-dialog"
import { BASE_URL_SECRET, ENTERPRISE_HOST_PUBLIC, refusedBecause, sendsTo, usedBy } from "@/hub-provider-accounts/text"
import { LEND_ONLY } from "@/provider-accounts/usage"
import { SELF_NODE, shortNodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const NODE: LinkedNode = {
  id: GPU, label: "gpu", kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const LOGIN_ID = "login-1"
const API_KEY = "sk-canary-web-0451"
const NOTICE = "Anthropic's terms let one person use a subscription."
const WARNING = "Sharing a consumer subscription across machines may break the provider's terms."
const STALE_STATUS = 412
const ACCEPTED = 202
const NOTICE_STATUS = 409
const HOUR_MS = 3_600_000
const READING = { observed_at_ms: Date.now(), windows: [{ label: "5h", used_percent: 40 }] }
const THRESHOLDS = { switch_below: 5, prefer_below: 20 }
const FLEET: FleetHubProviderAccount[] = [{
  provider: "anthropic", provider_name: "Anthropic", provider_account: "work", kind: "subscription", leasable: true, nodes: [GPU, NAS], ...THRESHOLDS,
  readings: [{ node: GPU, ...READING }, { node: NAS, ...READING, windows: [{ label: "5h", used_percent: 70 }] }],
}]
const fleetReply = (providerAccounts: FleetHubProviderAccount[], refreshing = false) => ({ provider_accounts: providerAccounts, refreshing })
const LISTING: HubProviderAccountsReply = {
  revision: "3",
  managed: true,
  provider_accounts: [
    { provider: "anthropic", provider_name: "Anthropic", provider_account: "work", kind: "subscription", leasable: true, assigned: false, shared_with: 1, ...THRESHOLDS },
    { provider: "openai", provider_name: "OpenAI", provider_account: "key", kind: "api_key", leasable: true, assigned: true, shared_with: 0, usage: { node: GPU, ...READING }, ...THRESHOLDS },
    { provider: "copilot", provider_name: "GitHub Copilot", provider_account: "github", kind: "subscription", leasable: false, assigned: false, shared_with: 0, ...THRESHOLDS },
  ],
}
const CHOICES: LoginChoice[] = [
  { provider: "anthropic", name: "Anthropic", source: "built_in", methods: ["subscription", "api_key"], key_optional: false, needs_host: false },
  { provider: "copilot-enterprise", name: "Copilot Enterprise", source: "built_in", methods: ["subscription"], key_optional: false, needs_host: true },
  { provider: "xai", name: "xAI", source: "built_in", methods: ["device", "browser", "api_key"], key_optional: false, needs_host: false },
  { provider: "ninfer", name: "Ninfer", source: "custom", methods: ["api_key"], key_optional: true, needs_host: false },
  { provider: "groq", name: "Groq", source: "catalog", methods: ["api_key"], key_optional: false, needs_host: false },
]
const ENTERPRISE_HOST = "acme.ghe.com"
const TOO_MANY = "The list must fit in one link message. Assign fewer accounts"
const TOO_MANY_STATUS = 422
const READING_POLL_MS = 1_000
const MICROTASK_TURNS = 20
const SERVER_ERROR = 500
const NOT_FOUND_STATUS = 404
const BAD_REQUEST = 400
const CREATED = 201
const LIST_FAILED = "The hub's accounts could not be read."
const REFRESH_FAILED = "The hub could not start a read."
const FAILED_READING = "The provider refused the account's sign-in. Sign in to it again on this server."

const OTHER_ACCOUNT = "That is another account than work, so nothing was saved."
const MODEL = { id: "anthropic/fast-v2", provider: "anthropic", name: "Fast Model", efforts: [], fast: false, contextWindow: 1000 }
const SECOND = { ...MODEL, id: "anthropic/long-v3", name: "Long Model" }
const CATALOG = { defaultModel: MODEL.id, models: [MODEL, SECOND, { ...MODEL, id: "local/dev", name: "Local Model", provider: "local" }] }
const CHAT_ACCESS = { part: { model: "chat" }, items: [MODEL.id, SECOND.id] }
const ACCOUNT_ACCESS = { part: "provider_account", items: ["anthropic:work", "anthropic:home"] }
const AUTHORIZE_URL = "https://example.invalid/authorize"
const REFUSED_ACCOUNT: FleetHubProviderAccount = { ...FLEET[0]!, hub_reading: { state: "failed", reading: false, reason: FAILED_READING, sign_in_refused: true } }

interface Sent {
  path: string
  method: string
  ifMatch: string | null
  body: unknown
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** Runs the promises a fetch answer starts, for tests whose timers are fake. */
const drained = () => act(async () => { for (let turn = 0; turn < MICROTASK_TURNS; turn++) await Promise.resolve() })
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

const apiKeyLogin = (state: Login["state"], extra: Partial<Login> = {}): Login => ({
  id: LOGIN_ID, provider: "anthropic", state, challenge: { kind: "api_key", env_hint: "ANTHROPIC_API_KEY" }, ...extra,
})

/** Answers each request from `answer`, or leaves it pending, and notes every request with a body, every key the page
 * stores, and apart from them every request for new readings, which the vault page sends as it opens. */
async function mount(page: ReactNode, answer: (sent: Sent) => Response | Promise<Response> | undefined) {
  const sent: Sent[] = []
  const refreshes: Sent[] = []
  const stored: string[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const request = { path: String(requested), method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
      if (request.path === NODES_PATH) return Response.json([NODE])
      if (request.path === LOGIN_CHOICES_PATH) return Response.json({ providers: CHOICES })
      if (request.path === FLEET_REFRESH_PATH) refreshes.push(request)
      else if (request.method !== "GET") sent.push(request)
      return answer(request) ?? new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: (key, value) => { stored.push(`${key}=${value}`) }, removeItem: () => {} },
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
        <TooltipProvider>{page}</TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, refreshes, stored, store }
}

const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)

async function click(id: string) {
  await act(async () => testId(id)!.click())
  await settled()
}

async function type(text: string, id = "login-secret") {
  const field = testId(id) as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

const nodeReadingTexts = () => [...document.querySelectorAll('[data-testid="hub-provider-account-reading"]')].map((reading) => reading.textContent)

async function providers(access: () => Response | Promise<Response> = () => Response.json({ blocked: { [MODEL.id]: { [RELEASE]: RELEASE } } })) {
  const { sent, store } = await mount(<><HubProvidersPage /><LimitQuestion /></>, ({ path }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([...FLEET, { ...FLEET[0]!, provider_account: "home" }]))
    if (path === SPACE_ACCESS_PATH) return access()
    if (path.startsWith(`${SPACES_PATH}/${RELEASE}/allow`)) return Response.json(written())
  })
  return { store, sent, requests: () => sent.filter(({ path }) => path === SPACE_ACCESS_PATH).map(({ body }) => body) }
}

test("Providers asks only for accounts until a model list opens and searches names and ids without reading again", async () => {
  const { store, sent, requests } = await providers()
  await act(async () => store.setState({ spaces: TEST_SPACES, modelCatalog: CATALOG }))
  expect(requests()).toEqual([ACCOUNT_ACCESS])
  expect(testIds("chat-models-fold").map(({ textContent }) => textContent)).toEqual([`${partTitle("models.chat")} · 2`, `${partTitle("models.chat")} · 1`])
  expect(testIds("chat-model").length).toBe(0)
  await click("chat-models-fold")
  expect(testIds("chat-model").length).toBe(2)
  const model = testId("chat-model")!
  expect(model.textContent).toContain(MODEL.name)
  expect(model.textContent).toContain(allowedIn(4, 5))
  await type(" LONG MODEL ", "chat-models-search")
  expect(testId("chat-models")?.textContent).not.toContain(MODEL.name)
  expect(testId("chat-model")?.textContent).toContain(SECOND.name)
  await type("absent", "chat-models-search")
  expect(testId("chat-models")?.textContent).toContain(NO_MATCHING_MODELS)
  await type("v2", "chat-models-search")
  await clickButton(testId("chat-model")!.querySelector('[data-testid="item-access-fold"]'))
  await clickButton(testId("chat-model")!.querySelector(`[data-space="${RELEASE}"] button`))
  expect(requests()).toEqual([ACCOUNT_ACCESS, CHAT_ACCESS])
  expect(sent.at(-1)?.body).toEqual({ part: CHAT_ACCESS.part, item: MODEL.id })
  expect(saveButton().disabled).toBe(false)
})

test("another provider reads only its own models and leaves the first access tree open", async () => {
  const slow = Promise.withResolvers<Response>()
  let waiting = false
  const { store, requests } = await providers(() => waiting ? slow.promise : Response.json({ blocked: {} }))
  await act(async () => store.setState({ spaces: TEST_SPACES, modelCatalog: CATALOG }))
  const [accounts, local] = testIds("chat-models-fold")
  await clickButton(accounts!)
  const tree = testId("chat-model")!.querySelector<HTMLButtonElement>('[data-testid="item-access-fold"]')!
  await clickButton(tree)
  waiting = true
  await clickButton(local!)
  const [first, second] = testIds("chat-models")
  expect(second!.textContent).toContain("Local Model")
  expect(second!.querySelector('[role="status"]')).not.toBeNull()
  expect(first!.querySelector('[role="status"]')).toBeNull()
  expect(tree.getAttribute("aria-expanded")).toBe("true")
  await act(async () => slow.resolve(new Response(null, { status: SERVER_ERROR })))
  expect(second!.textContent).toContain(ACCESS_FAILED)
  expect(first!.textContent).not.toContain(ACCESS_FAILED)
  await clickButton(local!)
  expect(tree.isConnected && tree.getAttribute("aria-expanded")).toBe("true")
  expect(requests()).toEqual([ACCOUNT_ACCESS, CHAT_ACCESS, { part: CHAT_ACCESS.part, items: ["local/dev"] }])
})

test("a failed model access read retries without reloading accounts and a closed fold stops following space changes", async () => {
  let down = false
  const { store, requests } = await providers(() => down ? new Response(null, { status: SERVER_ERROR }) : Response.json({ blocked: {} }))
  await act(async () => store.setState({ spaces: TEST_SPACES, modelCatalog: CATALOG }))
  down = true
  await click("chat-models-fold")
  expect(testId("chat-models")?.textContent).toContain(ACCESS_FAILED)
  down = false
  await clickButton(buttonNamed(TRY_AGAIN))
  expect(testId("chat-model")?.textContent).toContain(allowedIn(5, 5))
  await click("chat-models-fold")
  await act(async () => store.setState({ spaces: WITHOUT_CLIENT }))
  expect(requests()).toEqual([ACCOUNT_ACCESS, CHAT_ACCESS, CHAT_ACCESS, ACCOUNT_ACCESS])
})

test("when the model catalog has not arrived the fold waits for the socket before it can fail", async () => {
  const { store, requests } = await providers()
  let calls = 0
  const refreshModels = async () => { if (++calls > 1) store.setState({ modelCatalog: CATALOG }) }
  await act(async () => store.setState({ spaces: TEST_SPACES, refreshModels }))
  expect(calls).toBe(0)
  await click("chat-models-fold")
  expect(calls).toBe(0)
  expect(testId("chat-models")!.querySelector('[role="status"]')).not.toBeNull()
  expect(document.body.textContent).not.toContain(CHAT_MODELS_FAILED)
  await act(async () => store.setState({ chatConnection: "open" }))
  expect(testId("chat-models")?.textContent).toContain(CHAT_MODELS_FAILED)
  await clickButton(buttonNamed(TRY_AGAIN))
  expect(testId("chat-model")?.textContent).toContain(MODEL.name)
  expect(requests()).toEqual([ACCOUNT_ACCESS, CHAT_ACCESS])
})

test("with only General, Providers shows no model fold or account access and makes no access request", async () => {
  const { store, requests } = await providers()
  await act(async () => store.setState({ spaces: ONLY_GENERAL, modelCatalog: CATALOG }))
  expect(testIds("chat-models-fold").length).toBe(0)
  expect(testIds("item-access").length).toBe(0)
  expect(requests()).toEqual([])
})

test("the vault shows an account lent to several nodes with only the newest node's quota reading", async () => {
  const account = { ...FLEET[0]!, readings: [{ node: GPU, ...READING, observed_at_ms: READING.observed_at_ms - HOUR_MS }, FLEET[0]!.readings[1]!] }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([account])) : undefined))

  const readings = nodeReadingTexts()
  expect(readings).toHaveLength(1)
  expect(readings[0]).toContain(shortNodeId(NAS))
  expect(readings[0]).toContain("70% used")
  expect(readings[0]).not.toContain("40% used")
  expect(testId("hub-provider-account")?.textContent).toContain(usedBy(null, ["gpu", shortNodeId(NAS)]))
  expect(testId("hub-provider-account")!.querySelector('[data-testid="manage-nodes"]')!.parentElement!.parentElement!.textContent).toContain(account.provider_account)
})

test("the vault shows the hub's own quota reading alone when it is newer than every node's", async () => {
  const hub_reading = { state: "read" as const, reading: false, stale: false, observed_at_ms: READING.observed_at_ms + HOUR_MS, windows: [{ label: "5h", used_percent: 55 }] }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([{ ...FLEET[0]!, hub_reading }])) : undefined))

  expect(nodeReadingTexts()).toEqual([])
  expect(testId("hub-own-reading")?.textContent).toContain("55% used")
  expect(document.querySelectorAll('[role="progressbar"]')).toHaveLength(1)
})

test("the vault names a provider as the hub does, not by its slug", async () => {
  const custom = { ...FLEET[0]!, provider: "ninfer-4090", provider_name: "Ninfer 4090", kind: "api_key" as const }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([custom])) : undefined))

  const section = document.querySelector(`section[aria-label="${custom.provider_name}"]`)
  expect(section?.querySelector("h2")?.textContent).toBe(custom.provider_name)
  expect(document.querySelector(`section[aria-label="${custom.provider}"]`)).toBeNull()
})

test("the vault marks an account the hub only lends, and leaves the rest unmarked", async () => {
  const spare = { ...FLEET[0]!, provider_account: "spare", lend_only: true }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([...FLEET, spare])) : undefined))

  const cards = [...document.querySelectorAll('[data-testid="hub-provider-account"]')]
  expect(cards.map((card) => card.querySelector('[data-testid="hub-provider-account-lend-only"]')?.textContent ?? null)).toEqual([null, LEND_ONLY])
})

test("the vault lists the hub's models with the nodes each is lent to, and why it keeps one to itself without its address", async () => {
  const reason = "Its base URL or model reads a variable or a file, which never leaves the hub. Write them out in providers.toml to lend it"
  const endpoints: FleetHubEndpoint[] = [
    { class: "decisions", name: "judge", protocol: "openai", model: "gpt-judge", base_url: "https://judge.example/v1", keyed: true, lendable: true, nodes: [GPU] },
    { class: "embeddings", name: "secret-embed", protocol: "openai", model: "embed", keyed: false, lendable: false, unlendable: "reference", reason, nodes: [] },
    { class: "embeddings", name: "env", protocol: "openai", model: "{env:MODEL}", keyed: false, lendable: false, unlendable: "reference", reason, nodes: [] },
    { class: "decisions", name: "file", protocol: "openai", model: "{file:judge.txt}", keyed: false, lendable: false, unlendable: "reference", reason, nodes: [] },
  ]
  const { sent, store } = await mount(<HubProvidersPage />, ({ path }) => {
    if (path === FLEET_HUB_MODELS_PATH) return Response.json({ endpoints })
    if (path === SPACE_ACCESS_PATH) return Response.json({ blocked: {} })
  })
  await act(async () => store.setState({ spaces: TEST_SPACES }))
  expect(sent.filter(({ path }) => path === SPACE_ACCESS_PATH).map(({ body }) => body)).toEqual([
    { part: { model: "decision" }, items: ["judge/gpt-judge"] },
    { part: { model: "embedding" }, items: ["secret-embed/embed"] },
  ])

  const card = (endpoint: string) => document.querySelector<HTMLElement>(`[data-testid="hub-model"][data-endpoint="${endpoint}"]`)!
  for (const endpoint of ["embeddings/env", "decisions/file"]) expect(card(endpoint).querySelector('[data-testid="item-access"]')).toBeNull()
  expect(card("embeddings/secret-embed").querySelector('[data-testid="item-access"]')).not.toBeNull()
  expect(card("decisions/judge").textContent).toContain(usedBy(false, ["gpu"]))
  expect(card("decisions/judge").querySelector('[data-testid="manage-nodes"]')!.parentElement!.parentElement!.textContent).toContain("judge")
  expect(testId("hub-model-base-url")?.textContent).toContain(sendsTo("https://judge.example/v1"))
  const kept = card("embeddings/secret-embed")
  expect(kept.textContent).toContain(NEVER_LENT)
  expect(kept.textContent).toContain(reason)
  expect(kept.querySelector('[data-testid="hub-model-base-url"]')).toBeNull()
})

test("opening the vault asks the hub once to read its own subscriptions, with no node linked, and shows the reading", async () => {
  const own = (hub_reading: FleetHubProviderAccount["hub_reading"]): FleetHubProviderAccount => ({ ...FLEET[0]!, nodes: [], readings: [], hub_reading })
  let refreshed = false
  const { refreshes } = await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === FLEET_REFRESH_PATH && method === "POST") {
      refreshed = true
      return new Response(null, { status: ACCEPTED })
    }
    if (path !== FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return undefined
    return Response.json(fleetReply([own(refreshed ? { state: "read", reading: false, stale: false, ...READING } : { state: "not_read", reading: false })]))
  })

  expect(refreshes.map(({ method, path }) => [method, path])).toEqual([["POST", FLEET_REFRESH_PATH]])
  const reading = testId("hub-own-reading")!
  expect(reading.textContent).toContain(HUB_READER)
  expect(reading.textContent).toContain("5h · 40% used")
  expect(reading.querySelector('[role="progressbar"]')?.getAttribute("data-tier")).toBe("healthy")
  expect(testId("hub-provider-account")?.textContent).not.toContain(NO_READING)

  await click("hub-provider-accounts-refresh")

  expect(refreshes).toHaveLength(2)
})

test("the vault asks for new readings once as it opens under StrictMode, and again each time it opens", async () => {
  let reopen = () => {}
  function Reopened() {
    const [opened, setOpened] = useState(0)
    reopen = () => setOpened((count) => count + 1)
    return <HubProvidersPage key={opened} />
  }
  const { refreshes } = await mount(<StrictMode><Reopened /></StrictMode>, ({ path, method }) => {
    if (path === FLEET_REFRESH_PATH && method === "POST") return new Response(null, { status: ACCEPTED })
    return path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply(FLEET)) : undefined
  })
  const opened = refreshes.length

  await act(async () => reopen())
  await settled()

  expect([opened, refreshes.length]).toEqual([1, 2])
})

test("the vault keeps the accounts it read on screen while it reads them again", async () => {
  let reads = 0
  await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === FLEET_REFRESH_PATH && method === "POST") return new Response(null, { status: ACCEPTED })
    if (path !== FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return undefined
    reads++
    return reads === 1 ? Response.json(fleetReply(FLEET)) : undefined
  })

  expect(reads).toBe(2)
  expect(testId("hub-provider-account")?.textContent).toContain(usedBy(null, ["gpu"]))
  expect(document.body.textContent).not.toContain(LOADING_HUB_PROVIDER_ACCOUNTS)
})

test("a failed hub reading shows its reason", async () => {
  const failed: FleetHubProviderAccount = { ...FLEET[0]!, hub_reading: { state: "failed", reading: false, reason: FAILED_READING } }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([failed])) : undefined))

  expect(testId("hub-own-reading")?.textContent).toContain(FAILED_READING)
})

test("the hub's own reading shows a credit balance beside its windows", async () => {
  const note = { label: "Credits", detail: "21,103 left, in use" }
  const read: FleetHubProviderAccount = { ...FLEET[0]!, hub_reading: { state: "read", reading: false, stale: false, ...READING, notes: [note] } }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([read])) : undefined))

  expect(testId("hub-reading-note")?.textContent).toBe(noteText(note))
})

test("a failed read while the hub reads its quota stops reading the list and leaves Refresh to retry", async () => {
  const reading: FleetHubProviderAccount = { ...FLEET[0]!, hub_reading: { state: "not_read", reading: true } }
  let reads = 0
  let failing = false
  let accept = () => {}
  await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === FLEET_REFRESH_PATH && method === "POST") return new Promise<Response>((resolve) => { accept = () => resolve(new Response(null, { status: ACCEPTED })) })
    if (path !== FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return undefined
    reads++
    if (failing) return Response.json({ error: LIST_FAILED }, { status: SERVER_ERROR })
    return Response.json(reads === 1 ? fleetReply(FLEET) : fleetReply([reading], true))
  })
  jest.useFakeTimers()
  await act(async () => accept())
  await drained()
  expect((testId("hub-provider-accounts-refresh") as HTMLButtonElement).disabled).toBe(true)
  failing = true

  await act(async () => jest.advanceTimersByTime(READING_POLL_MS))
  await drained()
  const failedAt = reads
  expect(failedAt).toBe(3)
  await act(async () => jest.advanceTimersByTime(READING_POLL_MS * 3))
  await drained()

  expect(testId("hub-provider-accounts-failed")?.textContent).toBe(LIST_FAILED)
  expect(reads).toBe(failedAt)
  expect((testId("hub-provider-accounts-refresh") as HTMLButtonElement).disabled).toBe(false)
})

test("a refused refresh as the vault opens keeps its reason after the list is read again", async () => {
  let reads = 0
  await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === FLEET_REFRESH_PATH && method === "POST") return Response.json({ error: REFRESH_FAILED }, { status: SERVER_ERROR })
    if (path !== FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return undefined
    reads++
    return Response.json(fleetReply(FLEET))
  })

  expect(reads).toBe(2)
  expect(testId("hub-provider-accounts-refresh-failed")?.textContent).toBe(REFRESH_FAILED)
  expect(testId("hub-provider-accounts-failed")).toBeNull()
})

test("an API key login sends the key once, keeps it out of storage, and lists the saved account", async () => {
  let listed = 0
  let setupReads = 0
  const { sent, stored } = await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === "/api/setup") {
      setupReads++
      return Response.json({ model: { ready: true, model: "claude", provider: "anthropic", reason: null } })
    }
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply(listed++ === 0 ? [] : FLEET))
    if (path === LOGINS_PATH && method === "POST") return Response.json(apiKeyLogin("pending"), { status: 201 })
    if (path === loginFinishPath(LOGIN_ID)) return Response.json(apiKeyLogin("done", { provider_account: "work" }))
    return undefined
  })

  await click("hub-sign-in")
  await click("login-anthropic-api_key")
  await type(API_KEY)
  await act(async () => (testId("login-answer") as HTMLFormElement).requestSubmit())
  await settled()

  expect(sent.map(({ path, body }) => [path, body])).toEqual([
    [LOGINS_PATH, { provider: "anthropic", method: "api_key", notice_accepted: false }],
    [loginFinishPath(LOGIN_ID), { api_key: API_KEY }],
  ])
  expect(testId("login-done")?.textContent).toBe(signedInAs("work"))
  expect(stored.some((entry) => entry.includes(API_KEY))).toBe(false)
  expect(document.body.innerHTML.includes(API_KEY)).toBe(false)
  expect(listed).toBe(2)
  expect(setupReads).toBe(1)
})

test("a login and Refresh read again which accounts this hub uses, and a failed read says why", async () => {
  let ownReads = 0
  let failing = false
  await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === providerAccountsPath(SELF_NODE)) {
      ownReads++
      return failing ? Response.json({ error: LIST_FAILED }, { status: SERVER_ERROR }) : Response.json({ revision: "r1", across: [], providers: [] })
    }
    if (path === FLEET_REFRESH_PATH && method === "POST") return new Response(null, { status: ACCEPTED })
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply(FLEET))
    if (path === LOGINS_PATH && method === "POST") return Response.json(apiKeyLogin("pending"), { status: 201 })
    if (path === loginFinishPath(LOGIN_ID)) return Response.json(apiKeyLogin("done", { provider_account: "work" }))
    return undefined
  })
  const opened = ownReads
  expect(testId("hub-provider-account")?.textContent).toContain(usedBy(true, ["gpu"]))

  await click("hub-sign-in")
  await click("login-anthropic-api_key")
  await type(API_KEY)
  await act(async () => (testId("login-answer") as HTMLFormElement).requestSubmit())
  await settled()
  const signed = ownReads
  failing = true
  await click("hub-provider-accounts-refresh")

  expect([opened, signed, ownReads]).toEqual([1, 2, 3])
  expect(testId("hub-provider-account")?.textContent).toContain(usedBy(null, ["gpu"]))
  expect(testId("hub-own-provider-accounts-failed")?.textContent).toBe(hubOwnProviderAccountsFailed(LIST_FAILED))
})

test("a login with a provider notice begins only once the notice is accepted", async () => {
  const { sent } = await mount(<HubProvidersPage />, ({ path, body }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([]))
    if (path !== LOGINS_PATH) return undefined
    if (!(body as { notice_accepted: boolean }).notice_accepted) return Response.json({ error: "notice", kind: "notice_required", notice: NOTICE }, { status: NOTICE_STATUS })
    return Response.json({ ...apiKeyLogin("pending"), challenge: { kind: "paste", authorize_url: "https://example.invalid/authorize" } }, { status: 201 })
  })

  await click("hub-sign-in")
  await click("login-anthropic-subscription")
  expect(testId("login-notice")?.textContent).toBe(NOTICE)

  await click("login-accept-notice")

  expect(sent.map(({ body }) => (body as { notice_accepted: boolean }).notice_accepted)).toEqual([false, true])
  expect(testId("login-answer")).not.toBeNull()
})

test("starting again cancels the login still waiting", async () => {
  const { sent } = await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([]))
    if (path === LOGINS_PATH) return Response.json(apiKeyLogin("pending"), { status: 201 })
    if (path === loginPath(LOGIN_ID) && method === "DELETE") return new Response(null, { status: 204 })
    return undefined
  })

  await click("hub-sign-in")
  await click("login-anthropic-api_key")
  await click("login-restart")

  expect(sent.map(({ path, method }) => [method, path])).toEqual([["POST", LOGINS_PATH], ["DELETE", loginPath(LOGIN_ID)]])
})

const pasteLogin = (state: Login["state"], extra: Partial<Login> = {}): Login => ({ ...apiKeyLogin(state, extra), challenge: { kind: "paste", authorize_url: AUTHORIZE_URL } })

test("only a refused sign-in is marked on its card, and every subscription but no key can be signed in to again", async () => {
  const listed: FleetHubProviderAccount[] = [
    REFUSED_ACCOUNT,
    { ...FLEET[0]!, provider_account: "unread", hub_reading: { state: "failed", reading: false, reason: LIST_FAILED } },
    { ...FLEET[0]!, provider_account: "key", kind: "api_key" },
  ]
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply(listed)) : undefined))

  const cards = [...document.querySelectorAll('[data-testid="hub-provider-account"]')]
  expect(cards.map((card) => card.querySelector('[data-testid="hub-provider-account-sign-in-refused"]')?.textContent ?? null)).toEqual([SIGN_IN_REFUSED, null, null])
  expect(cards.map((card) => card.querySelector('[data-testid="sign-in-again"]') !== null)).toEqual([true, true, false])
})

test("signing in again skips the picker, names the account it replaces, and reads the accounts again", async () => {
  let ownReads = 0
  const { sent, refreshes } = await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([REFUSED_ACCOUNT]))
    if (path === FLEET_REFRESH_PATH) return new Response(null, { status: ACCEPTED })
    if (path === providerAccountsPath(SELF_NODE)) {
      ownReads++
      return Response.json({ revision: "r1", across: [], providers: [] })
    }
    if (path === LOGINS_PATH && method === "POST") return Response.json(pasteLogin("pending"), { status: CREATED })
    if (path === loginFinishPath(LOGIN_ID)) return Response.json(pasteLogin("done", { provider_account: "work" }))
    return undefined
  })
  const before = [refreshes.length, ownReads]

  await click("sign-in-again")
  expect(testId("hub-login")?.textContent).toContain(signInAgainTitle("work"))
  expect(testId("login-choices")).toBeNull()
  await type("code")
  await act(async () => (testId("login-answer") as HTMLFormElement).requestSubmit())
  await settled()

  expect(sent.map(({ path, body }) => [path, body])).toEqual([
    [LOGINS_PATH, { provider: "anthropic", method: "subscription", notice_accepted: false, provider_account: "work" }],
    [loginFinishPath(LOGIN_ID), { pasted: "code" }],
  ])
  expect(testId("login-done")?.textContent).toBe(signedInAgainAs("work"))
  expect([refreshes.length, ownReads]).toEqual(before.map((count) => count + 1))
})

test("signing in again to another account says nothing was saved, and Start again returns to the same account", async () => {
  const { sent } = await mount(<HubProvidersPage />, ({ path, method }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([REFUSED_ACCOUNT]))
    if (path === LOGINS_PATH && method === "POST") return Response.json(pasteLogin("pending"), { status: CREATED })
    if (path === loginFinishPath(LOGIN_ID)) return Response.json(pasteLogin("failed", { problem: { kind: "other_account", error: OTHER_ACCOUNT } }))
    return undefined
  })

  await click("sign-in-again")
  await type("code")
  await act(async () => (testId("login-answer") as HTMLFormElement).requestSubmit())
  await settled()
  expect(testId("login-ended")?.textContent).toContain(OTHER_ACCOUNT)

  await click("login-restart")
  expect(testId("login-answer")).not.toBeNull()
  expect(sent.filter(({ path }) => path === LOGINS_PATH).map(({ body }) => (body as { provider_account: string }).provider_account)).toEqual(["work", "work"])
})

test("a machine too old to sign in to a saved account again says to update it", async () => {
  await mount(<HubProvidersPage />, ({ path }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([REFUSED_ACCOUNT]))
    return path === LOGINS_PATH ? Response.json({ error: "unknown field" }, { status: BAD_REQUEST }) : undefined
  })

  await click("sign-in-again")

  expect(testId("login-refused")?.textContent).toBe(UPDATE_TO_SIGN_IN)
})

test("a provider with several subscription logins asks which one to sign in again with", async () => {
  const { sent } = await mount(<HubProvidersPage />, ({ path }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([{ ...REFUSED_ACCOUNT, provider: "xai", provider_name: "xAI" }]))
    return path === LOGINS_PATH ? Response.json({ ...pasteLogin("pending"), provider: "xai" }, { status: CREATED }) : undefined
  })

  await click("sign-in-again")
  expect([...testId("login-methods")!.querySelectorAll("button")].map((button) => button.textContent)).toEqual([METHOD_LABELS.device, METHOD_LABELS.browser])
  expect(sent).toEqual([])
  await click("login-method-browser")

  expect(sent.map(({ body }) => body)).toEqual([{ provider: "xai", method: "browser", notice_accepted: false, provider_account: "work" }])
})

test("a node's assignment saves the checked accounts against the revision read, and shows the provider's warning", async () => {
  const { sent } = await mount(<NodeHubProviderAccounts node={GPU} />, ({ path, method, body }) => {
    if (path !== hubProviderAccountsPath(GPU)) return undefined
    if (method === "GET") return Response.json(LISTING)
    const assigned = (body as { assigned: { provider: string; provider_account: string }[] }).assigned
    return Response.json({ revision: "4", managed: true, provider_accounts: LISTING.provider_accounts.map((providerAccount) => ({ ...providerAccount, assigned: assigned.some((held) => held.provider_account === providerAccount.provider_account), ...(providerAccount.provider_account === "work" ? { warning: WARNING } : {}) })) })
  })
  expect(testId("node-hub-provider-accounts-warning")).toBeNull()

  await act(async () => document.querySelector<HTMLButtonElement>('[data-provider-account="anthropic/work"]')!.click())
  await click("save-hub-provider-accounts")

  expect(sent).toEqual([{
    path: hubProviderAccountsPath(GPU), method: "PUT", ifMatch: '"3"',
    body: { assigned: [{ provider: "anthropic", provider_account: "work" }, { provider: "openai", provider_account: "key" }] },
  }])
  expect(testId("node-hub-provider-accounts-saved")?.textContent).toBe(ASSIGNMENT_SAVED)
  expect(testId("node-hub-provider-accounts-warning")?.textContent).toBe(WARNING)
  expect(document.querySelector('[data-provider-account="anthropic/work"]')?.getAttribute("aria-checked")).toBe("true")
})

test("a keyless account saves as keyless, apart from a key stored under the same name", async () => {
  const listing: HubProviderAccountsReply = {
    ...LISTING,
    provider_accounts: [
      { provider: "ninfer", provider_name: "Ninfer", provider_account: "default", kind: "keyless", leasable: true, assigned: true, shared_with: 0, ...THRESHOLDS },
      { provider: "ninfer", provider_name: "Ninfer", provider_account: "default", kind: "api_key", leasable: true, assigned: false, shared_with: 0, ...THRESHOLDS },
    ],
  }
  const { sent } = await mount(<NodeHubProviderAccounts node={GPU} />, ({ path }) => (path === hubProviderAccountsPath(GPU) ? Response.json(listing) : undefined))

  await act(async () => document.querySelectorAll<HTMLButtonElement>('[data-provider-account="ninfer/default"]')[1]!.click())
  await click("save-hub-provider-accounts")

  expect(sent[0]?.body).toEqual({ assigned: [{ provider: "ninfer", provider_account: "default", keyless: true }, { provider: "ninfer", provider_account: "default" }] })
})

test("an assignment saved over another change says to reload", async () => {
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path, method }) => {
    if (path !== hubProviderAccountsPath(GPU)) return undefined
    if (method === "GET") return Response.json(LISTING)
    return Response.json({ error: "stale", kind: "stale_revision" }, { status: STALE_STATUS })
  })

  await act(async () => document.querySelector<HTMLButtonElement>('[data-provider-account="openai/key"]')!.click())
  await click("save-hub-provider-accounts")

  expect(testId("node-hub-provider-accounts-failure")?.textContent).toBe(STALE_ASSIGNMENT)
})

const checkbox = (providerAccount: string) => document.querySelector<HTMLButtonElement>(`[data-provider-account="${providerAccount}"]`)!

test("the save bar shows only while the checked accounts differ from what the node was given", async () => {
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path }) => (path === hubProviderAccountsPath(GPU) ? Response.json(LISTING) : undefined))
  expect(testId("node-hub-provider-accounts-save-bar")).toBeNull()

  await act(async () => checkbox("openai/key").click())
  expect(testId("save-hub-provider-accounts")).not.toBeNull()

  await act(async () => checkbox("openai/key").click())
  expect(testId("node-hub-provider-accounts-save-bar")).toBeNull()
})

test("a Copilot token the server did not sign in for is listed but never offered to a node", async () => {
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path }) => (path === hubProviderAccountsPath(GPU) ? Response.json(LISTING) : undefined))

  expect(checkbox("copilot/github").disabled).toBe(true)
  expect(checkbox("anthropic/work").disabled).toBe(false)
  expect(testId("node-hub-provider-accounts")?.textContent).toContain(NEVER_LENT_DETAIL)
  expect(testId("node-hub-provider-account-revoke-note")).toBeNull()
})

test("a Copilot account the server signed in to is offered, with what revoking its token does", async () => {
  const providerAccounts = LISTING.provider_accounts.map((providerAccount) => (providerAccount.provider === "copilot" ? { ...providerAccount, leasable: true } : providerAccount))
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path }) => (path === hubProviderAccountsPath(GPU) ? Response.json({ ...LISTING, provider_accounts: providerAccounts }) : undefined))

  expect(checkbox("copilot/github").disabled).toBe(false)
  expect(testId("node-hub-provider-account-revoke-note")?.textContent).toBe(COPILOT_REVOKE_NOTE)
})

test("a node this server does not manage says so and offers nothing new", async () => {
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path }) => (path === hubProviderAccountsPath(GPU) ? Response.json({ ...LISTING, managed: false }) : undefined))

  expect(testId("node-hub-provider-accounts-unmanaged")?.textContent).toBe(NOT_MANAGED_NOTICE)
  expect(checkbox("anthropic/work").disabled).toBe(true)
  expect(checkbox("openai/key").disabled).toBe(false)
})

test("a node this server has no pairing with says why it borrows nothing, with no error", async () => {
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path }) => (path === hubProviderAccountsPath(GPU) ? Response.json({ error: "No node with this id is paired with this server", kind: "unknown_node" }, { status: NOT_FOUND_STATUS }) : undefined))

  expect(testId("node-hub-provider-accounts-unpaired")?.textContent).toContain(NOT_PAIRED_NOTICE)
  expect(testId("node-hub-provider-accounts-failed")).toBeNull()
})

test("a list too large for the link shows the hub's reason", async () => {
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path, method }) => {
    if (path !== hubProviderAccountsPath(GPU)) return undefined
    if (method === "GET") return Response.json(LISTING)
    return Response.json({ error: TOO_MANY, kind: "too_many_provider_accounts", limit_bytes: 65536 }, { status: TOO_MANY_STATUS })
  })

  await act(async () => checkbox("anthropic/work").click())
  await click("save-hub-provider-accounts")

  expect(testId("node-hub-provider-accounts-failure")?.textContent).toBe(TOO_MANY)
})

test.each([
  { leasable: false, shown: NEVER_LENT_DETAIL },
  { leasable: true, shown: COPILOT_REVOKE_NOTE },
])("the vault says whether it lends a Copilot account (lendable: $leasable)", async ({ leasable, shown }) => {
  const copilot: FleetHubProviderAccount = { provider: "copilot", provider_name: "GitHub Copilot", provider_account: "github", kind: "subscription", leasable, nodes: [], readings: [], ...THRESHOLDS }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([copilot])) : undefined))

  expect(testId("hub-provider-account")?.textContent).toContain(shown)
})

test("the vault says why it keeps a custom provider's definition to itself", async () => {
  const gateway: FleetHubProviderAccount = { provider: "gateway", provider_name: "Gateway", provider_account: "work", kind: "api_key", leasable: false, unlendable: "reference", nodes: [GPU], readings: [], ...THRESHOLDS }
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([gateway])) : undefined))

  expect(testId("hub-provider-account")?.textContent).toContain(unlendableDetail("reference"))
  expect(testId("hub-provider-account")?.textContent).toContain(usedBy(null, ["gpu"]))
  expect(unlendableDetail("reference")).not.toBe(NEVER_LENT_DETAIL)
})

test("the sign-in picker lists built-in providers first and narrows to what the search names", async () => {
  await mount(<HubProvidersPage />, ({ path }) => (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH ? Response.json(fleetReply([])) : undefined))
  await click("hub-sign-in")
  const listed = () => [...document.querySelectorAll('[data-testid="login-choice"]')].map((row) => row.querySelector(".font-mono")?.textContent)
  expect(listed()).toEqual(CHOICES.map((choice) => choice.provider))

  await type("nin", "login-search")

  expect(listed()).toEqual(["ninfer"])
  expect(testId("login-choices")?.textContent).toContain("Custom")
  await type("no such provider", "login-search")
  expect(testId("login-no-match")).not.toBeNull()
})

test("a GitHub Enterprise login asks for its host, refuses public GitHub, and sends the host it was given", async () => {
  const { sent } = await mount(<HubProvidersPage />, ({ path }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([]))
    if (path === LOGINS_PATH) return Response.json({ id: LOGIN_ID, provider: "copilot-enterprise", state: "pending", challenge: { kind: "device_code", verification_uri: `https://${ENTERPRISE_HOST}/login/device`, user_code: "ABCD-1234" } }, { status: 201 })
    return undefined
  })
  await click("hub-sign-in")
  await click("login-copilot-enterprise-subscription")
  expect(testId("login-host-form")).not.toBeNull()

  await type("github.com", "login-host")
  await act(async () => (testId("login-host-form") as HTMLFormElement).requestSubmit())
  expect(testId("login-host-hint")?.textContent).toBe(ENTERPRISE_HOST_PUBLIC)
  expect(sent).toEqual([])

  await type(ENTERPRISE_HOST, "login-host")
  await act(async () => (testId("login-host-form") as HTMLFormElement).requestSubmit())
  await settled()

  expect(sent.map(({ path, body }) => [path, body])).toEqual([[LOGINS_PATH, { provider: "copilot-enterprise", method: "subscription", notice_accepted: false, host: ENTERPRISE_HOST }]])
  expect(testId("login-user-code")).not.toBeNull()
})

const CUSTOM_URL = "https://ninfer.example.com/v1"

test("a custom provider is added with its key saved as an account, after the form refuses a URL that would carry a secret", async () => {
  const { sent } = await mount(<HubProvidersPage />, ({ path }) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json(fleetReply([]))
    if (path === HUB_PROVIDERS_PATH) return Response.json({ provider: "ninfer" }, { status: 201 })
    if (path === LOGINS_PATH) return Response.json({ ...apiKeyLogin("pending"), provider: "ninfer" }, { status: 201 })
    if (path === loginFinishPath(LOGIN_ID)) return Response.json({ ...apiKeyLogin("done"), provider: "ninfer", provider_account: "default" })
    return undefined
  })
  await click("hub-add-provider")
  const form = () => testId("hub-provider-form")!.querySelector("form")!

  await type("Ninfer", "provider-name")
  await type(`${CUSTOM_URL}?key=sk`, "provider-base-url")
  await act(async () => form().requestSubmit())
  expect(testId("hub-provider-form")?.textContent).toContain(BASE_URL_SECRET)
  expect(sent).toEqual([])

  await type(CUSTOM_URL, "provider-base-url")
  await type("large, small", "provider-models")
  await type(API_KEY, "provider-key")
  await act(async () => form().requestSubmit())
  await settled()

  expect(sent.map(({ path, body }) => [path, body])).toEqual([
    [HUB_PROVIDERS_PATH, { name: "Ninfer", protocol: "openai", base_url: CUSTOM_URL, models: ["large", "small"], keyed: true }],
    [LOGINS_PATH, { provider: "ninfer", method: "api_key", notice_accepted: false }],
    [loginFinishPath(LOGIN_ID), { api_key: API_KEY }],
  ])
  expect(testId("hub-provider-form")).toBeNull()
})

test("an account of a custom provider shows where it sends, and the node's page says why the node refused it", async () => {
  const custom = { provider: "ninfer", provider_name: "Ninfer", provider_account: "default", kind: "keyless", leasable: true, ...THRESHOLDS, base_url: CUSTOM_URL } as const
  await mount(<NodeHubProviderAccounts node={GPU} />, ({ path }) => (path === hubProviderAccountsPath(GPU)
    ? Response.json({ ...LISTING, provider_accounts: [{ ...custom, assigned: true, shared_with: 0 }], refused: [{ slug: "ninfer", code: "slug_taken" }] })
    : undefined))

  expect(testId("node-hub-provider-account-base-url")?.textContent).toBe(sendsTo(CUSTOM_URL))
  expect(testId("node-hub-provider-refused")?.textContent).toBe(refusedBecause("ninfer", "slug_taken"))
})
