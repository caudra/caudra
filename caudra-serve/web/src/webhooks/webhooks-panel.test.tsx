import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { createAppStore, DEVICE_TOKEN, StoreContext, webhooksOn, type AppStore } from "@/store"
import { inSpace } from "@/env/text"
import { GENERAL } from "@/spaces/api"
import { spaceOf } from "@/spaces/model"
import { moreElsewhere, SPACE_GONE, TRY_AGAIN } from "@/spaces/text"
import { CLIENT, RELEASE, spacesHub, TEST_SPACES, WITHOUT_CLIENT, type SpacesHub } from "@/test/spaces"
import { INVALID_TOKEN, REFUSED_SETTINGS, tokenPath, TOKENS_PATH, type MailToken, type NewMailToken } from "@/webhooks/api"
import { DEFAULT_SETTINGS, LABEL_REQUIRED, SCOPE_REQUIRED } from "#web/webhooks/model"
import { TOKEN_SPACE } from "#web/messaging/space-field"
import { CreateWebhook, MESSAGING_UNAVAILABLE, NEVER_USED, NO_WEBHOOKS, POLICIES, REVOKED, SHOWN_ONCE, SIGNED, WebhookList, WebhooksPanel } from "#web/webhooks/webhooks-panel"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import type { AppRouter } from "#web/router"
import { pathText } from "#web/spaces/switch"
import { Routed } from "#web/test/router"
import { buttonNamed, changeElsewhere, choose as pick, mount as mountPage, saidOfNewHome, unmount } from "#web/test/spaces"

const SECRET = "secret-0123456789abcdef"
const SIGNING_KEY = "signing-key-fedcba9876543210"
const LABEL = "nightly-ci"
const ALIAS = "@ci-watcher"
const TOPIC = "ci.**"
const CREATED = 201
const NO_CONTENT = 204
const BAD_REQUEST = 400
const NOT_FOUND = 404
const SERVER_ERROR = 500
const UNAVAILABLE = 503
const USED = Date.UTC(2026, 10, 1, 12)
const CARD = '[data-testid="webhook-card"]'
const NEW_TOKEN = "New token"
const PANEL = <WebhooksPanel open onOpenChange={() => {}} onCloseAutoFocus={() => {}} />
/** The page of `space`, or of every space for null. */
const page = (space: string | null) => pageAddress(pageNamed("agents"), space)

const TOKEN: MailToken = {
  ...DEFAULT_SETTINGS,
  id: "mtk_01m74j70wseejvse8rx38arjz7",
  label: "home-assistant",
  scopes: { aliases: ["@house-agent"], topics: ["home.*"] },
  signed: true,
  created_ms: USED,
  revoked_ms: null,
  last_used_ms: null,
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  localStorage.clear()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  unmount()
})

type Asked = { method: string; path: string; body?: unknown }

/** A hub holding `tokens` that records each request. With `refusal` it
 * refuses every change, and a listing too unless the refusal is a 400. */
function fakeHub(tokens: MailToken[], refusal: { status: number; reason: string } | null = null) {
  const held = new Map(tokens.map((token) => [token.id, token]))
  const asked: Asked[] = []
  const fetch = async (path: string, init?: RequestInit) => {
    if (!path.startsWith(TOKENS_PATH)) return new Promise<Response>(() => undefined)
    const method = init?.method ?? "GET"
    asked.push({ method, path, ...(init?.body ? { body: JSON.parse(String(init.body)) } : {}) })
    if (refusal !== null && (method !== "GET" || refusal.status !== BAD_REQUEST)) return Response.json({ reason: refusal.reason }, { status: refusal.status })
    if (path === TOKENS_PATH && method === "GET") return Response.json([...held.values()])
    if (path === TOKENS_PATH) {
      const { signed, ...settings } = JSON.parse(String(init!.body)) as NewMailToken
      const token: MailToken = { ...settings, id: "mtk_new", signed, created_ms: USED, revoked_ms: null, last_used_ms: null }
      held.set(token.id, token)
      return Response.json({ token, secret: SECRET, ...(signed ? { signing_key: SIGNING_KEY } : {}) }, { status: CREATED })
    }
    const token = [...held.values()].find((token) => path === tokenPath(token.id))!
    if (method === "PATCH") {
      const changed = { ...token, ...(JSON.parse(String(init!.body)) as Partial<MailToken>) }
      held.set(token.id, changed)
      return Response.json(changed)
    }
    held.set(token.id, { ...token, revoked_ms: USED })
    return new Response(null, { status: NO_CONTENT })
  }
  return { fetch, asked }
}

function hubStore(fetch: (path: string, init?: RequestInit) => Promise<Response>): AppStore {
  const stored = new Map([[DEVICE_TOKEN, "token"]])
  return createAppStore({
    fetch,
    storage: {
      getItem: (key) => stored.get(key) ?? null,
      setItem: (key, value) => void stored.set(key, value),
      removeItem: (key) => void stored.delete(key),
    },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

function mount(store: AppStore, element: ReactNode, at = page(null)) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext.Provider value={store}><Routed at={at}>{element}</Routed></StoreContext.Provider>))
}

async function click(element: Element | null | undefined) {
  await act(async () => (element as HTMLElement).click())
  await act(async () => undefined)
}

function byTestId(id: string): HTMLElement | null {
  return document.querySelector(`[data-testid="${id}"]`)
}

/** The input or select a form field labelled `name` holds. */
function field(name: string): HTMLInputElement | HTMLSelectElement {
  const label = [...document.querySelectorAll("label")].find((label) => label.firstChild?.textContent === name)!
  return label.querySelector("input, select")!
}

async function type(name: string, value: string) {
  const element = field(name)
  const prototype = element instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype
  await act(async () => {
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(element, value)
    element.dispatchEvent(new Event(element instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }))
  })
}

async function submit() {
  await act(async () => (byTestId("webhook-form") as HTMLFormElement).requestSubmit())
  await act(async () => undefined)
}

async function closeDialog() {
  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))
  await act(async () => undefined)
}

/** Opens the card's menu, and answers the labels of its items. */
async function openMenu(card: Element): Promise<(string | null)[]> {
  const trigger = card.querySelector<HTMLElement>('[aria-label^="Actions for"]')!
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent)
}

async function choose(card: Element, testId: string) {
  await openMenu(card)
  await click(byTestId(testId))
}

/** Opens the token's details from its card's title. */
async function openDetails(card: Element): Promise<HTMLElement> {
  await click(card.querySelector('[data-testid="webhook-label"]')!.closest("button"))
  return byTestId("webhook-details")!
}

test.each([
  ["routes no mail", UNAVAILABLE],
  ["predates webhooks", NOT_FOUND],
])("a hub that %s shows webhooks as unavailable and offers none", async (_, status) => {
  const store = hubStore(fakeHub([], { status, reason: "mail_unavailable" }).fetch)
  mount(store, <WebhookList />)

  await act(() => store.getState().refreshWebhooks())

  expect(store.getState().webhookListing).toEqual({ kind: "unavailable" })
  expect(webhooksOn(store.getState())).toBe(false)
  expect(document.body.textContent).toContain(MESSAGING_UNAVAILABLE)
  expect(byTestId("webhooks-error")).toBeNull()
})

test("tokens that could not be listed are listed again when asked, which a refused revocation does not offer", async () => {
  const hub = fakeHub([TOKEN])
  let isDown = true
  const store = hubStore(async (path, init) => (isDown ? new Response("down", { status: SERVER_ERROR }) : hub.fetch(path, init)))
  mount(store, <WebhookList />)
  await act(() => store.getState().refreshWebhooks())
  const shown = () => [byTestId("webhooks-error") !== null, buttonNamed(TRY_AGAIN) !== null, document.querySelectorAll(CARD).length]
  expect(shown()).toEqual([true, true, 0])

  isDown = false
  await click(buttonNamed(TRY_AGAIN))
  expect(shown()).toEqual([false, false, 1])

  isDown = true
  await choose(document.querySelector(CARD)!, "revoke-webhook")
  await click(byTestId("confirm-revoke-webhook"))
  expect(shown()).toEqual([true, false, 1])
})

test("going online asks the hub for its tokens, so the menu knows whether to offer webhooks", async () => {
  const hub = fakeHub([])
  const store = hubStore(hub.fetch)

  await act(async () => store.setState({ connection: "online" }))

  expect(hub.asked).toContainEqual({ method: "GET", path: TOKENS_PATH })
  expect(webhooksOn(store.getState())).toBe(true)
})

test("each token's card shows its policy and use, and its details its id, scopes and limits, never a secret", async () => {
  const store = hubStore(fakeHub([TOKEN, { ...TOKEN, id: "mtk_used", last_used_ms: USED }]).fetch)
  mount(store, <WebhookList />)

  await act(() => store.getState().refreshWebhooks())

  const [card, used] = [...document.querySelectorAll(CARD)]
  expect(card.querySelector('[data-testid="webhook-label"]')?.textContent).toBe(TOKEN.label)
  expect(card.querySelector('[data-testid="webhook-policy"]')?.textContent).toBe(POLICIES.hold.badge)
  expect(card.querySelector(`[data-testid="webhook-signed"][aria-label="${SIGNED}"]`)).not.toBeNull()
  expect(card.querySelector('[data-testid="webhook-used"]')?.textContent).toBe(NEVER_USED)
  expect(used.querySelector('[data-testid="webhook-used"]')?.textContent).not.toBe(NEVER_USED)

  const details = await openDetails(card)
  expect(details.querySelector('[data-testid="webhook-id"]')?.textContent).toBe(TOKEN.id)
  const scopes = details.querySelector('[data-testid="webhook-scopes"]')?.textContent
  expect(scopes).toContain("Names@house-agentTopicshome.*")
  expect(scopes).toContain("Limits60 requests a minute")
  expect(scopes).toContain("SignatureRequired")
})

test("a hub with no tokens says how to start", async () => {
  const store = hubStore(fakeHub([]).fetch)
  mount(store, <WebhookList />)

  await act(() => store.getState().refreshWebhooks())

  expect(document.body.textContent).toContain(NO_WEBHOOKS)
})

test("the create form names what to fix and sends nothing until it parses", async () => {
  const hub = fakeHub([])
  const store = hubStore(hub.fetch)
  mount(store, <CreateWebhook />)

  await click(byTestId("new-webhook"))
  await submit()

  expect(document.body.textContent).toContain(LABEL_REQUIRED)
  expect(document.body.textContent).toContain(SCOPE_REQUIRED)
  expect(hub.asked.filter((request) => request.method === "POST")).toEqual([])
})

test("a created token's secret and signing key show once, in the dialog alone", async () => {
  const hub = fakeHub([])
  const store = hubStore(hub.fetch)
  mount(store, <CreateWebhook />)

  await click(byTestId("new-webhook"))
  await type("Label", ` ${LABEL} `)
  await type("Messaging names", ALIAS)
  await type("Topic patterns", TOPIC)
  await type("Policy", "accept")
  await click(document.querySelector('input[type="checkbox"]'))
  await submit()

  expect(hub.asked).toContainEqual({
    method: "POST",
    path: TOKENS_PATH,
    body: { label: LABEL, scopes: { aliases: [ALIAS], topics: [TOPIC] }, policy: "accept", rate_per_minute: 60, daily_messages: 1000, daily_bytes: DEFAULT_SETTINGS.daily_bytes, signed: true },
  })
  expect(byTestId("webhook-secret")?.textContent).toBe(SECRET)
  expect(byTestId("webhook-signing-key")?.textContent).toBe(SIGNING_KEY)
  expect(document.body.textContent).toContain(SHOWN_ONCE)
  const state = JSON.stringify(store.getState())
  expect(state).toContain(LABEL)
  expect(state).not.toContain(SECRET)
  expect(state).not.toContain(SIGNING_KEY)
  expect(JSON.stringify({ ...localStorage })).not.toContain(SECRET)

  await closeDialog()
  expect(document.body.textContent).not.toContain(SECRET)
  await click(byTestId("new-webhook"))
  expect(document.body.textContent).not.toContain(SECRET)
  expect(byTestId("webhook-form")).not.toBeNull()
})

test("only a token of another space says so on its card and in its details", async () => {
  const store = hubStore(fakeHub([TOKEN, { ...TOKEN, id: "mtk_release", scopes: { ...TOKEN.scopes, space: RELEASE } }]).fetch)
  mount(store, <WebhookList />)
  await act(async () => {
    store.setState({ spaces: TEST_SPACES })
    await store.getState().refreshWebhooks()
  })

  const cards = [...document.querySelectorAll(CARD)]
  expect(cards.map((card) => card.querySelector('[data-testid="webhook-used"]')?.textContent)).toEqual([NEVER_USED, `Release · ${NEVER_USED}`])
  const scopes = async (card: Element) => (await openDetails(card)).querySelector('[data-testid="webhook-scopes"]')?.textContent
  expect(await scopes(cards[1]!)).toStartWith("SpaceCaudra/ReleaseNames@house-agent")
  await closeDialog()
  expect(await scopes(cards[0]!)).toStartWith("Names@house-agent")
})

test("the page of a space lists its tokens alone, and those of the other spaces once asked, until it is that of another space", async () => {
  const token = (label: string, space?: string, revoked_ms: number | null = null): MailToken => ({ ...TOKEN, id: `mtk_${label}`, label, scopes: { ...TOKEN.scopes, space }, revoked_ms })
  const hub = spacesHub({ answers: { [TOKENS_PATH]: [token("home"), token("release", RELEASE), token("client", CLIENT), token("old", CLIENT, USED)] } })
  const { router } = await mountPage(hub, PANEL, { at: page(RELEASE) })
  const listed = () => [...document.querySelectorAll('[data-testid="webhook-label"]')].map(({ textContent }) => textContent)
  expect([listed(), byTestId("webhooks-elsewhere")?.textContent, byTestId("revoked-webhooks") === null]).toEqual([["release"], moreElsewhere(2), true])

  await click(byTestId("webhooks-elsewhere"))
  expect(listed()).toEqual(["home", "release", "client"])
  await click(byTestId("webhooks-elsewhere"))
  expect(listed()).toEqual(["release"])

  await click(byTestId("webhooks-elsewhere"))
  expect((await openDetails(document.querySelector(CARD)!)).textContent).toContain("home")
  await act(() => router.navigate({ to: page(CLIENT) }))
  expect([listed(), byTestId("webhook-details") === null]).toEqual([["client"], true])
})

test.each<[string, string | null, string | null, { space?: string }]>([
  ["General unless another space is picked", null, null, {}],
  ["the picked space", null, "Client", { space: CLIENT }],
  ["the space whose page is open", RELEASE, null, { space: RELEASE }],
  ["General on its page", GENERAL, null, {}],
])("a new token goes to %s", async (_, shown, picked, expected) => {
  const hub = fakeHub([])
  const store = hubStore(hub.fetch)
  store.setState({ spaces: TEST_SPACES })
  mount(store, <CreateWebhook />, page(shown))

  await click(byTestId("new-webhook"))
  const space = shown && spaceOf(TEST_SPACES, shown)
  expect(document.querySelector('[role="dialog"] h2')?.textContent).toBe(inSpace(NEW_TOKEN, space ? pathText(TEST_SPACES, space) : null))
  expect(byTestId("new-thing-space")?.textContent).toBe(shown === null ? "General" : undefined)
  if (picked) await pick(byTestId("new-thing-space"), picked)
  await type("Label", LABEL)
  await type("Messaging names", ALIAS)
  await submit()

  expect(hub.asked.filter(({ method }) => method === "POST").map(({ body }) => (body as NewMailToken).scopes)).toEqual([{ aliases: [ALIAS], topics: [], ...expected }])
})

const titleIn = (space: string) => inSpace(NEW_TOKEN, pathText(TEST_SPACES, spaceOf(TEST_SPACES, space)!))
const formTitle = () => document.querySelector('[role="dialog"] h2')?.textContent

test.each<[string, (page: { hub: SpacesHub; store: AppStore; router: AppRouter }) => Promise<unknown>, string]>([
  ["the page behind it is that of another space", ({ router }) => act(() => router.navigate({ to: page(RELEASE) })), titleIn(RELEASE)],
  ["its space is deleted", ({ hub, store }) => changeElsewhere(hub, store, WITHOUT_CLIENT), NEW_TOKEN],
])("the form of a new token starts anew once %s", async (_, change, title) => {
  const hub = spacesHub()
  const opened = await mountPage(hub, <CreateWebhook />, { at: page(CLIENT) })
  await click(byTestId("new-webhook"))
  await type("Label", LABEL)
  expect([formTitle(), field("Label").value]).toEqual([titleIn(CLIENT), LABEL])

  await change({ hub, ...opened })
  expect([formTitle(), field("Label").value]).toEqual([title, ""])
})

test("the secret of a new token stays when the page behind it is that of another space", async () => {
  const hub = spacesHub({ answers: { [TOKENS_PATH]: [] }, write: () => Response.json({ token: TOKEN, secret: SECRET }, { status: CREATED }) })
  const { router } = await mountPage(hub, PANEL, { at: page(CLIENT) })
  await click(byTestId("new-webhook"))
  await type("Label", LABEL)
  await type("Messaging names", ALIAS)
  await submit()
  await act(() => router.navigate({ to: page(RELEASE) }))

  expect(byTestId("webhook-secret")?.textContent).toBe(SECRET)
})

test("a new token does not go to a picked space that is deleted", async () => {
  const hub = spacesHub()
  const { store } = await mountPage(hub, <CreateWebhook />, { at: page(null) })
  await click(byTestId("new-webhook"))
  await pick(byTestId("new-thing-space"), "Client")
  expect(saidOfNewHome(byTestId("save-webhook"))).toEqual([TOKEN_SPACE, false])

  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  expect(saidOfNewHome(byTestId("save-webhook"))).toEqual([SPACE_GONE, true])
})

test("a refused create keeps the form and says why in words", async () => {
  const store = hubStore(fakeHub([], { status: BAD_REQUEST, reason: INVALID_TOKEN }).fetch)
  mount(store, <CreateWebhook />)

  await click(byTestId("new-webhook"))
  await type("Label", LABEL)
  await type("Messaging names", "not a name")
  await submit()

  expect(byTestId("webhook-form-error")?.textContent).toBe(REFUSED_SETTINGS)
  expect(byTestId("webhook-secret")).toBeNull()
})

test("editing a token sends only what changed, and the card shows it", async () => {
  const hub = fakeHub([TOKEN])
  const store = hubStore(hub.fetch)
  mount(store, <WebhookList />)
  await act(() => store.getState().refreshWebhooks())

  await choose(document.querySelector(CARD)!, "edit-webhook")
  expect(document.querySelector('input[type="checkbox"]')).toBeNull()
  await type("Policy", "accept")
  await submit()

  expect(hub.asked.filter((request) => request.method === "PATCH")).toEqual([{ method: "PATCH", path: tokenPath(TOKEN.id), body: { policy: "accept" } }])
  expect(byTestId("webhook-form")).toBeNull()
  expect(byTestId("webhook-policy")?.textContent).toBe(POLICIES.accept.badge)
})

test.each([
  ["its menu", (card: Element) => choose(card, "revoke-webhook")],
  ["its details", async (card: Element) => click((await openDetails(card)).querySelector('[data-testid="webhook-details-revoke"]'))],
])("revoking a token from %s asks first, then folds it under the revoked tokens, with Details its only action", async (_, revoke) => {
  const hub = fakeHub([TOKEN])
  const store = hubStore(hub.fetch)
  mount(store, <WebhookList />)
  await act(() => store.getState().refreshWebhooks())

  await revoke(document.querySelector(CARD)!)
  expect(hub.asked.some((request) => request.method === "DELETE")).toBe(false)
  await click(byTestId("confirm-revoke-webhook"))

  expect(hub.asked).toContainEqual({ method: "DELETE", path: tokenPath(TOKEN.id) })
  await closeDialog()
  expect(document.querySelector(CARD)).toBeNull()
  expect(document.body.textContent).toContain(NO_WEBHOOKS)
  await click(byTestId("revoked-webhooks"))
  const card = document.querySelector(CARD)!
  expect(card.textContent).toContain(REVOKED)
  expect(await openMenu(card)).toEqual(["Details…"])
})
