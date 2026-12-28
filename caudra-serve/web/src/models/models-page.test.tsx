import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { KEY_HINTS, keyHint, LISTING_MODELS, MODEL_HINT, MODEL_LIST_HINT, SIGN_IN_HINT } from "#web/models/endpoint-dialog"
import { NO_IMAGE_MATCH } from "#web/models/image-model"
import { ModelsPage, MODELS_UNSUPPORTED } from "#web/models/models-page"
import { testNodeId } from "@/test/ids"
import { availableImagesPath, availablePath, classPath, endpointPath, IMAGE_MODELS_READ_OPERATION, IMAGE_MODELS_WRITE_OPERATION, imageModelsPath, MODELS_AVAILABLE_OPERATION, MODELS_READ_OPERATION, MODELS_TEST_OPERATION, MODELS_WRITE_OPERATION, modelsPath, renamePath, testPath, type ClassReply, type Endpoint, type EndpointDraft, type ImageModelsReply, type ModelsReply, type Preset } from "@/models/api"
import { CHOSEN_BUT_OFF, CLASS_EMPTY, DEFAULT_IMAGE, FROM_HUB, IMAGE_SERVICE_GONE, IMAGE_SOURCES, imagesNotListed, keepLabel, KEY_FOR_NEW_ADDRESS, KEY_LABELS, LAPSED_NOTICES, LENT_NAME_TAKEN, LENT_OFFERS, lentUseLabel, NO_IMAGE_SERVICE, nodesFollow, OFF, OTHER_MODELS, referenceHint, RENAMED, STALE_FORM, switchOffer, TURNED_OFF, URL_NEEDED_TO_LIST } from "@/models/form"
import { MODELS_ASSIGNMENT_SAVED } from "@/headless/use-hub-provider-accounts"
import { KEY_ON_SAVE, LEND_THE_KEY, LENT_WITHOUT_KEY } from "#web/hub-provider-accounts/node-models"
import { hubModelsPath, type HubModelsReply, type ListedHubEndpoint } from "@/hub-provider-accounts/api"
import { endpointRefusedBecause } from "@/hub-provider-accounts/text"
import { appRouter } from "#web/router"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"

const GPU = testNodeId("gpu")
const REVISION = "rev-1"
const CHANGED_REVISION = "rev-2"
const STALE_STATUS = 412
const KEY = "sk-canary-models-web-5531"
const LATENCY_MS = 31
const WIDTH = 1024
const OPERATIONS = [MODELS_READ_OPERATION, MODELS_WRITE_OPERATION, MODELS_TEST_OPERATION]
const preset = (name: string, extra: Partial<Preset> = {}): Preset => ({
  name, label: name, protocol: "openai", base_url: `https://api.${name}.example/v1`, model: `${name}-embed`, key_url: `https://${name}.example/keys`, keyless: false, dimensions: true, ...extra,
})
const VOYAGE = preset("voyage", { label: "Voyage AI", dimensions: false })
const LOCAL: Endpoint = {
  name: "local", protocol: "openai", base_url: "http://127.0.0.1:11434/v1", model: "nomic-embed-text", dimensions: null, key: "stored", allow_http: false, preset: null, source: "own", problem: null,
}
const empty = (protocols: string[]): ClassReply => ({ active: null, applies: "now", protocols, endpoints: [], presets: [] })
const REPLY: ModelsReply = {
  revision: REVISION,
  decisions: empty(["typesafe", "openai", "google"]),
  embeddings: { active: "local", applies: "now", protocols: ["openai"], endpoints: [LOCAL], presets: [preset("openai", { label: "OpenAI" }), VOYAGE] },
}

const RENAMED_TO = "laptop"
const CONFLICT_STATUS = 409
const NAME_IN_USE = "This node has an endpoint of this kind by that name. Choose another name"
const LENT = "hub-judge"
const LEASE_ENDED = "The hub lends this endpoint, but its key lease ended. It is used again once the hub lends the key"
const KEY_UNSET_REASON = "Its key comes from a variable that is not set where the hub runs. Set it there, or save the key on the hub's Models page, to lend it"
const lentEndpoint = (extra: Partial<ListedHubEndpoint>): ListedHubEndpoint => ({
  class: "decisions", name: "judge", protocol: "openai", model: "gpt-judge", base_url: "https://judge.example/v1", keyed: true, lendable: true, assigned: false, ...extra,
})
const HUB_MODELS: HubModelsReply = {
  revision: "7",
  managed: true,
  endpoints: [
    lentEndpoint({}),
    lentEndpoint({ class: "embeddings", name: "local-embed", keyed: false }),
    lentEndpoint({ name: "env-judge", base_url: undefined, keyed: false, lendable: false, unlendable: "key_unset", reason: KEY_UNSET_REASON }),
  ],
  refused: [{ class: "decisions", name: "judge", code: "name_taken" }],
}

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
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** Mounts the page for GPU, answering capabilities and the list from `operations` and the `current` reply, and anything else from `answer`. */
async function mount(answer: (sent: Sent) => Response | Promise<Response> | undefined = () => undefined, operations = OPERATIONS, current = () => REPLY) {
  const sent: Sent[] = []
  const answers: string[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const request = { path: String(requested), method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
      sent.push(request)
      if (request.path === capabilitiesPath(GPU)) return Response.json({ version: 1, operations })
      if (request.path === modelsPath(GPU)) {
        const reply = current()
        answers.push(JSON.stringify(reply))
        return Response.json(reply)
      }
      return answer(request) ?? new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/nodes/${GPU}/models`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><ModelsPage node={GPU} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, answers, writes: () => sent.filter(({ method }) => method !== "GET") }
}

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

async function type(id: string, text: string) {
  const field = testId(id) as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function openMenu(card: HTMLElement) {
  await act(async () => void testId("model-menu", card)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
}

/** Opens a card's menu and picks the action `id`. */
async function menuAction(card: HTMLElement, id: string) {
  await openMenu(card)
  await click(testId(id))
}

const card = (name: string) => document.querySelector<HTMLElement>(`[data-endpoint="${name}"]`)!
const within = (parent: HTMLElement, label: string) => [...parent.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === label) ?? null

test("each class lists its endpoints with the one in use, and an empty class says what it lacks", async () => {
  await mount()

  expect(testId("models-empty-decisions")?.textContent).toBe(CLASS_EMPTY.decisions)
  const local = card("local")
  expect(testId("model-in-use", local)).not.toBeNull()
  expect(testId("model-key-state", local)?.textContent).toContain(KEY_LABELS.stored)
  expect(local.textContent).toContain("127.0.0.1:11434")
  expect(local.textContent).toContain("nomic-embed-text")
})

test("a node that does not serve its models says so and reads nothing", async () => {
  const { sent } = await mount(undefined, ["settings.read"])

  expect(testId("models-unsupported")?.textContent).toBe(MODELS_UNSUPPORTED)
  expect(sent.map(({ path }) => path)).toEqual([capabilitiesPath(GPU)])
})

test("a node that lets this page only read its models offers no change and no test", async () => {
  await mount(undefined, [MODELS_READ_OPERATION])

  const local = card("local")
  expect(testId("models-add-embeddings")).toBeNull()
  expect(testId("model-test-saved", local)).toBeNull()
  expect(testId("model-menu", local)).toBeNull()
  expect((testId("models-active-embeddings") as HTMLButtonElement).disabled).toBe(true)
})

test("a node that lets this page change but not test its models offers no test anywhere", async () => {
  await mount(undefined, [MODELS_READ_OPERATION, MODELS_WRITE_OPERATION])

  await openMenu(card("local"))
  expect(testId("model-test-menu")).toBeNull()
  await click(testId("model-edit"))

  expect(testId("model-test")).toBeNull()
  expect(testId("model-save")).not.toBeNull()
})

test("the decision models link to this node's Decisions settings", async () => {
  await mount()

  expect(testId("models-decision-settings")?.getAttribute("href")).toBe(`/nodes/${GPU}/settings/decisions`)
})

test("Stop using sends the read revision and says when the change applies", async () => {
  const { writes } = await mount(({ path }) => (path === classPath(GPU, "embeddings") ? Response.json({ revision: "rev-2", active: null, applies: "now" }) : undefined))

  await menuAction(card("local"), "model-stop")

  expect(writes()).toEqual([{ path: classPath(GPU, "embeddings"), method: "PUT", ifMatch: `"${REVISION}"`, body: { active: null } }])
  expect(testId("models-notice")?.textContent).toBe(TURNED_OFF)
})

test("a test of a saved endpoint shows its latency and vector width on the card", async () => {
  await mount(({ path }) => (path === testPath(GPU, "embeddings", "local") ? Response.json({ outcome: "passed", latency_ms: LATENCY_MS, model: LOCAL.model, width: WIDTH, probability: null }) : undefined))

  await click(testId("model-test-saved", card("local")))

  const result = testId("model-test-result", card("local"))!
  expect(result.dataset.outcome).toBe("passed")
  expect(result.textContent).toBe(`${LOCAL.model} answered in ${LATENCY_MS} ms with ${WIDTH} dimensions`)
})

test("adding Voyage asks for no width, tests the draft with the typed key, then saves it against the revision", async () => {
  const { writes } = await mount(({ path }) => {
    if (path === testPath(GPU, "embeddings", "voyage")) return Response.json({ outcome: "failed", reason: "401 the key was refused" })
    if (path === endpointPath(GPU, "embeddings", "voyage")) return Response.json({ revision: "rev-2", added: true, active: false, applies: "now" }, { status: 201 })
    return undefined
  })

  await click(testId("models-add-embeddings"))
  await click(testId("model-preset-voyage"))
  expect(testId("model-dimensions")).toBeNull()
  expect(testId("model-base-url")).toBeNull()
  expect(testId("model-get-key")?.getAttribute("href")).toBe(VOYAGE.key_url)
  await type("model-key", KEY)
  await click(testId("model-test"))
  expect(testId("model-test-result")?.textContent).toBe("401 the key was refused")
  await click(testId("model-save"))

  const draft = { protocol: "openai", base_url: VOYAGE.base_url, model: VOYAGE.model, api_key: KEY, preset: "voyage" }
  expect(writes()).toEqual([
    { path: testPath(GPU, "embeddings", "voyage"), method: "POST", ifMatch: null, body: draft },
    { path: endpointPath(GPU, "embeddings", "voyage"), method: "PUT", ifMatch: `"${REVISION}"`, body: draft },
  ])
  expect(testId("model-dialog")).toBeNull()
})

test("adding Copilot asks for no key and saves the draft without one", async () => {
  const copilot = preset("copilot", { label: "GitHub Copilot Luna Decisions", protocol: "copilot", base_url: "https://api.githubcopilot.com", model: "gpt-6-luna-decisions", key_url: null })
  const reply: ModelsReply = { ...REPLY, decisions: { ...empty(["typesafe", "openai", "google", "copilot"]), presets: [copilot] } }
  const { writes } = await mount(({ path }) => {
    if (path === endpointPath(GPU, "decisions", "copilot")) return Response.json({ revision: "rev-2", added: true, active: true, applies: "now" }, { status: 201 })
    return undefined
  }, OPERATIONS, () => reply)

  await click(testId("models-add-decisions"))
  await click(testId("model-preset-copilot"))
  expect(testId("model-key")).toBeNull()
  expect(testId("model-sign-in")?.textContent).toContain(SIGN_IN_HINT)
  await click(testId("model-save"))

  const draft = { protocol: "copilot", base_url: copilot.base_url, model: copilot.model, preset: "copilot" }
  expect(writes()).toEqual([{ path: endpointPath(GPU, "decisions", "copilot"), method: "PUT", ifMatch: `"${REVISION}"`, body: draft }])
})

test("a test of an edited address asks for the key and never sends the saved one there", async () => {
  const { writes } = await mount()

  await menuAction(card("local"), "model-edit")
  await type("model-base-url", "https://elsewhere.example/v1")
  await click(testId("model-test"))

  expect(testId("model-test-result")?.textContent).toBe(KEY_FOR_NEW_ADDRESS)
  expect(writes()).toEqual([])
})

const savesLocal = ({ path }: { path: string }) => (path === endpointPath(GPU, "embeddings", "local") ? Response.json({ revision: "rev-2", added: false, active: true, applies: "now" }) : undefined)

test("an endpoint reading a reference names it, and a typed reference shows and saves as written", async () => {
  const { writes } = await mount(savesLocal, OPERATIONS, () => ({ ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [{ ...LOCAL, key: "env", api_key_text: "{env:LOCAL_KEY}" }] } }))

  await menuAction(card("local"), "model-edit")
  expect(document.getElementById(testId("model-key")!.getAttribute("aria-describedby")!)?.textContent).toBe(referenceHint("{env:LOCAL_KEY}"))
  expect(testId("model-keyless-check")?.getAttribute("aria-checked")).toBe("false")
  await type("model-key", "{file:~/local.key}")
  expect(testId("model-key")?.getAttribute("type")).toBe("text")
  await click(testId("model-save"))

  expect(writes().map(({ body }) => (body as EndpointDraft).api_key)).toEqual(["{file:~/local.key}"])
})

test("an endpoint with no key opens with no key chosen and saves it so", async () => {
  const { writes } = await mount(savesLocal, OPERATIONS, () => ({ ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [{ ...LOCAL, key: "none", api_key_text: "" }] } }))

  await menuAction(card("local"), "model-edit")
  expect(testId("model-keyless-check")?.getAttribute("aria-checked")).toBe("true")
  expect((testId("model-key") as HTMLInputElement).disabled).toBe(true)
  await click(testId("model-save"))

  expect(writes().map(({ body }) => (body as EndpointDraft).keyless)).toEqual([true])
})

const USAGE_PROVIDERS = [{ slug: "ninfer", name: "Ninfer 4090" }]
const counted = (extra: Partial<Endpoint>): ModelsReply => ({ ...REPLY, usage_providers: USAGE_PROVIDERS, embeddings: { ...REPLY.embeddings, endpoints: [{ ...LOCAL, ...extra }] } })

test.each([
  ["an older node asks nothing", REPLY, undefined],
  ["an inferred provider is named as automatic", counted({ default_usage_provider: "ninfer" }), "Automatic (Ninfer 4090)"],
  ["a chosen provider shows by name", counted({ usage_provider: "ninfer", default_usage_provider: null }), "Ninfer 4090"],
])("the form's usage provider: %s", async (_, reply, shown) => {
  await mount(undefined, OPERATIONS, () => reply)
  await menuAction(card("local"), "model-edit")

  expect(testId("model-usage-provider")?.textContent).toBe(shown)
})

test("an edit keeps the provider the endpoint's usage counts under", async () => {
  const { writes } = await mount(({ path }) => (path === endpointPath(GPU, "embeddings", "local") ? Response.json({ revision: "rev-2", added: false, active: true, applies: "now" }) : undefined), OPERATIONS, () => counted({ usage_provider: "ninfer" }))

  await menuAction(card("local"), "model-edit")
  await click(testId("model-save"))

  expect(writes().map(({ body }) => (body as EndpointDraft).usage_provider)).toEqual(["ninfer"])
})

/** Mounts the page so the first save of `local` finds the models already at `changed`, refused as stale. */
async function mountChangedUnderTheForm(changed: ClassReply) {
  let reply = REPLY
  return mount(({ path, ifMatch }) => {
    if (path !== endpointPath(GPU, "embeddings", "local")) return undefined
    if (ifMatch === `"${REVISION}"`) {
      reply = { ...REPLY, revision: CHANGED_REVISION, embeddings: changed }
      return Response.json({ error: "stale" }, { status: STALE_STATUS })
    }
    return Response.json({ revision: "rev-3", added: false, active: true, applies: "now" })
  }, OPERATIONS, () => reply)
}

test("a stale save saves nothing until Reload shows the endpoint as the node holds it, then saves against that", async () => {
  const moved = { ...LOCAL, model: "mxbai-embed-large" }
  const { writes } = await mountChangedUnderTheForm({ ...REPLY.embeddings, endpoints: [moved] })

  await menuAction(card("local"), "model-edit")
  await type("model-model", "typed-over")
  await click(testId("model-save"))
  expect(testId("model-stale")?.textContent).toBe(STALE_FORM)
  expect((testId("model-save") as HTMLButtonElement).disabled).toBe(true)
  await click(testId("model-reload"))
  expect((testId("model-model") as HTMLInputElement).value).toBe(moved.model)
  await click(testId("model-save"))

  expect(writes().map(({ ifMatch }) => ifMatch)).toEqual([`"${REVISION}"`, `"${CHANGED_REVISION}"`])
  expect(testId("model-dialog")).toBeNull()
})

test("Reload closes the form when the endpoint it edits is gone", async () => {
  await mountChangedUnderTheForm({ ...REPLY.embeddings, active: null, endpoints: [] })

  await menuAction(card("local"), "model-edit")
  await click(testId("model-save"))
  await click(testId("model-reload"))

  expect(testId("model-dialog")).toBeNull()
})

test("a model the hub lends is marked as the hub's, offers no edit or remove, and its class says why it is off once the lease ends", async () => {
  const lent: Endpoint = { ...LOCAL, name: LENT, base_url: "https://judge.example/v1", key: "lease_ended", source: "hub", problem: LEASE_ENDED }
  const reply: ModelsReply = { ...REPLY, decisions: { ...empty(["openai"]), active: LENT, active_source: "hub", lapsed: { name: LENT, reason: "lease_ended" }, endpoints: [lent] } }
  await mount(undefined, OPERATIONS, () => reply)

  const row = card(LENT)
  expect(testId("model-from-hub", row)?.textContent).toBe(FROM_HUB)
  expect(testId("model-key-state", row)?.textContent).toContain(KEY_LABELS.lease_ended)
  expect(testId("models-lapsed-decisions")?.textContent).toBe(LAPSED_NOTICES.lease_ended(LENT))
  expect(testId("model-in-use", row)).toBeNull()
  expect(testId("model-chosen-off", row)?.textContent).toBe(CHOSEN_BUT_OFF)
  await openMenu(row)
  expect(testId("model-edit")).toBeNull()
  expect(testId("model-remove")).toBeNull()
  expect(testId("model-stop")).not.toBeNull()
})

test("using a model the hub lends chooses the hub's, never one of the node's by that name", async () => {
  const lent: Endpoint = { ...LOCAL, name: LENT, key: "hub", source: "hub" }
  const reply: ModelsReply = { ...REPLY, decisions: { ...empty(["openai"]), endpoints: [lent] } }
  const { writes } = await mount(({ path }) => (path === classPath(GPU, "decisions") ? Response.json({ revision: CHANGED_REVISION, active: LENT, active_source: "hub", applies: "now" }) : undefined), OPERATIONS, () => reply)

  await menuAction(card(LENT), "model-use")

  expect(writes()).toEqual([{ path: classPath(GPU, "decisions"), method: "PUT", ifMatch: `"${REVISION}"`, body: { active: LENT, source: "hub" } }])
})

const LENT_JUDGE: Endpoint = { ...LOCAL, name: LENT, key: "hub", source: "hub" }
const usesLent = (path: string) => (path === classPath(GPU, "decisions") ? Response.json({ revision: CHANGED_REVISION, active: LENT, active_source: "hub", applies: "now" }) : undefined)
const offeredNames = () => [...document.querySelectorAll('[data-testid="models-use-lent"]')].map((button) => button.textContent)

test("while decisions are off, each model the hub lends that the node can use is offered, and Use chooses the hub's", async () => {
  const unusable: Endpoint = { ...LENT_JUDGE, name: "env-judge", problem: KEY_UNSET_REASON }
  const reply: ModelsReply = { ...REPLY, decisions: { ...empty(["openai"]), endpoints: [LENT_JUDGE, unusable] } }
  const { writes } = await mount(({ path }) => usesLent(path), OPERATIONS, () => reply)

  expect(testId("models-lent-decisions")?.textContent).toBe(LENT_OFFERS.decisions)
  expect(offeredNames()).toEqual([lentUseLabel(LENT)])
  await click(testId("models-use-lent"))

  expect(writes()).toEqual([{ path: classPath(GPU, "decisions"), method: "PUT", ifMatch: `"${REVISION}"`, body: { active: LENT, source: "hub" } }])
})

test.each([
  ["another model is in use", { active: LOCAL.name, endpoints: [LOCAL, LENT_JUDGE] }, OPERATIONS],
  ["its key lease ended", { endpoints: [{ ...LENT_JUDGE, key: "lease_ended" as const }] }, OPERATIONS],
  ["the page may only read the models", { endpoints: [LENT_JUDGE] }, [MODELS_READ_OPERATION]],
])("no lasting offer while %s", async (_, decisions, operations) => {
  const reply: ModelsReply = { ...REPLY, decisions: { ...empty(["openai"]), ...decisions } }
  await mount(undefined, operations, () => reply)

  expect(testId("models-lent-decisions")).toBeNull()
  expect(offeredNames()).toEqual([])
})

test("a hub's model whose name the node took for one of its own turns the class off, and the node's own is not shown in use", async () => {
  const reply: ModelsReply = { ...REPLY, embeddings: { ...REPLY.embeddings, active: LOCAL.name, active_source: "hub", lapsed: { name: LOCAL.name, reason: "name_taken" } } }
  await mount(undefined, OPERATIONS, () => reply)

  expect(testId("models-lapsed-embeddings")?.textContent).toBe(LAPSED_NOTICES.name_taken(LOCAL.name))
  expect(testId("models-active-embeddings")?.textContent).toBe(OFF)
  expect(testId("model-in-use", card(LOCAL.name))).toBeNull()
})

test("a chosen model neither the node nor its hub defines turns its class off and the picker says Off", async () => {
  const reply: ModelsReply = { ...REPLY, embeddings: { ...REPLY.embeddings, active: LENT, lapsed: { name: LENT, reason: "missing" } } }
  await mount(undefined, OPERATIONS, () => reply)

  expect(testId("models-lapsed-embeddings")?.textContent).toBe(LAPSED_NOTICES.missing(LENT))
  expect(testId("models-active-embeddings")?.textContent).toBe(OFF)
})

test("the hub's models card lends only what the hub may lend, says why it keeps one and why the node refused one, and saves against the revision", async () => {
  const { writes } = await mount(({ path, method }) => {
    if (path !== hubModelsPath(GPU)) return undefined
    return Response.json(method === "PUT" ? { ...HUB_MODELS, revision: "8", endpoints: HUB_MODELS.endpoints.map((endpoint) => ({ ...endpoint, assigned: endpoint.lendable })) } : HUB_MODELS)
  })

  const row = (endpoint: string) => document.querySelector<HTMLElement>(`[data-testid="node-hub-model"][data-endpoint="${endpoint}"]`)!
  const box = (endpoint: string) => row(endpoint).querySelector<HTMLButtonElement>('[role="checkbox"]')!
  expect(box("decisions/env-judge").disabled).toBe(true)
  expect(testId("node-hub-model-unlendable", row("decisions/env-judge"))?.textContent).toBe(KEY_UNSET_REASON)
  expect(testId("node-hub-model-refused", row("decisions/judge"))?.textContent).toBe(endpointRefusedBecause("judge", "name_taken"))
  await click(box("decisions/judge"))
  await click(box("embeddings/local-embed"))
  await click(testId("save-hub-models"))

  expect(writes()).toEqual([{
    path: hubModelsPath(GPU), method: "PUT", ifMatch: '"7"',
    body: { assigned: [{ class: "decisions", name: "judge" }, { class: "embeddings", name: "local-embed", keyless: true }] },
  }])
  expect(testId("node-hub-models-saved")?.textContent).toBe(MODELS_ASSIGNMENT_SAVED)
})

test("a save on the hub's models card lists the model it lends on the page without a reload", async () => {
  const offered: HubModelsReply = { ...HUB_MODELS, refused: [], endpoints: [lentEndpoint({ class: "embeddings", name: "local-embed", keyed: false })] }
  const lentModel: Endpoint = { ...LOCAL, name: "local-embed", key: "none", source: "hub" }
  let lending = false
  await mount(({ path, method }) => {
    if (path !== hubModelsPath(GPU)) return undefined
    if (method !== "PUT") return Response.json(offered)
    lending = true
    return Response.json({ ...offered, revision: "8", endpoints: offered.endpoints.map((endpoint) => ({ ...endpoint, assigned: true })) })
  }, OPERATIONS, () => (lending ? { ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [LOCAL, lentModel] } } : REPLY))
  const box = document.querySelector<HTMLElement>('[data-testid="node-hub-model"][data-endpoint="embeddings/local-embed"]')!.querySelector<HTMLButtonElement>('[role="checkbox"]')!
  expect(document.querySelector('[data-endpoint="local-embed"]')).toBeNull()

  await click(box)
  await click(testId("save-hub-models"))

  expect(testId("model-from-hub", card("local-embed"))?.textContent).toBe(FROM_HUB)
})

test.each([
  ["models-switch-use", [{ path: classPath(GPU, "embeddings"), method: "PUT", ifMatch: `"${REVISION}"`, body: { active: "local-embed", source: "hub" } }]],
  ["models-switch-keep", []],
])("lending a model while another is in use offers to switch to it, and %s answers the offer", async (answer, switched) => {
  const offered: HubModelsReply = { ...HUB_MODELS, refused: [], endpoints: [lentEndpoint({ class: "embeddings", name: "local-embed", keyed: false })] }
  const lentModel: Endpoint = { ...LOCAL, name: "local-embed", key: "none", source: "hub" }
  let lending = false
  const { writes } = await mount(({ path, method }) => {
    if (path === classPath(GPU, "embeddings")) return Response.json({ revision: CHANGED_REVISION, active: "local-embed", active_source: "hub", applies: "now" })
    if (path !== hubModelsPath(GPU)) return undefined
    if (method !== "PUT") return Response.json(offered)
    lending = true
    return Response.json({ ...offered, revision: "8", endpoints: offered.endpoints.map((endpoint) => ({ ...endpoint, assigned: true })) })
  }, OPERATIONS, () => (lending ? { ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [LOCAL, lentModel] } } : REPLY))
  await click(document.querySelector<HTMLElement>('[data-testid="node-hub-model"][data-endpoint="embeddings/local-embed"]')!.querySelector<HTMLButtonElement>('[role="checkbox"]'))
  await click(testId("save-hub-models"))

  expect(testId("models-switch-embeddings")?.textContent).toBe(switchOffer(LOCAL.name, "local-embed"))
  expect(testId("models-switch-keep")?.textContent).toBe(keepLabel(LOCAL.name))
  await click(testId(answer))

  expect(writes().filter(({ path }) => path !== hubModelsPath(GPU))).toEqual(switched)
  expect(testId("models-switch-embeddings")).toBeNull()
})

test("Remove asks first, then removes against the revision", async () => {
  const { writes } = await mount(({ path }) => (path === endpointPath(GPU, "embeddings", "local") ? Response.json({ revision: "rev-2", deactivated: true, applies: "now" }) : undefined))

  await menuAction(card("local"), "model-remove")
  expect(writes()).toEqual([])
  await click(testId("model-remove-confirm"))

  expect(writes()).toEqual([{ path: endpointPath(GPU, "embeddings", "local"), method: "DELETE", ifMatch: `"${REVISION}"`, body: null }])
})

test("Rename sends the new name against the revision, says so, and closes", async () => {
  const { writes } = await mount(({ path }) => (path === renamePath(GPU, "embeddings", "local") ? Response.json({ ...REPLY, revision: CHANGED_REVISION, active: true, applies: "now" }) : undefined))

  await menuAction(card("local"), "model-rename")
  expect((testId("model-rename-submit") as HTMLButtonElement).disabled).toBe(true)
  await type("model-rename-name", RENAMED_TO)
  await click(testId("model-rename-submit"))

  expect(writes()).toEqual([{ path: renamePath(GPU, "embeddings", "local"), method: "POST", ifMatch: `"${REVISION}"`, body: { to: RENAMED_TO } }])
  expect(testId("models-notice")?.textContent).toBe(RENAMED)
  expect(testId("model-rename-dialog")).toBeNull()
})

test("a rename the node refuses keeps the dialog open on why", async () => {
  await mount(({ path }) => (path === renamePath(GPU, "embeddings", "local") ? Response.json({ error: NAME_IN_USE, kind: "name_in_use" }, { status: CONFLICT_STATUS }) : undefined))

  await menuAction(card("local"), "model-rename")
  await type("model-rename-name", RENAMED_TO)
  await click(testId("model-rename-submit"))

  expect(testId("model-rename-failed")?.textContent).toBe(NAME_IN_USE)
  expect(testId("model-rename-dialog")).not.toBeNull()
})

test.each([
  [[], null],
  [[testNodeId("laptop")], nodesFollow(1)],
  [[testNodeId("laptop"), testNodeId("desk")], nodesFollow(2)],
])("on a hub, the rename dialog says how many nodes borrowing the model follow it", async (lentTo, said) => {
  const reply: ModelsReply = { ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [{ ...LOCAL, lent_to: lentTo }] } }
  await mount(undefined, OPERATIONS, () => reply)

  await menuAction(card("local"), "model-rename")

  expect(testId("model-rename-nodes")?.textContent ?? null).toBe(said)
})

test("a model the hub lends offers no rename, and a model of the node's own cannot take its name", async () => {
  const lent: Endpoint = { ...LOCAL, name: LENT, key: "hub", source: "hub" }
  const reply: ModelsReply = { ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [LOCAL, lent] } }
  const { writes } = await mount(undefined, OPERATIONS, () => reply)

  await openMenu(card(LENT))
  expect(testId("model-rename")).toBeNull()
  await menuAction(card("local"), "model-rename")
  await type("model-rename-name", LENT)

  expect(testId("model-rename-problem")?.textContent).toBe(LENT_NAME_TAKEN)
  expect((testId("model-rename-submit") as HTMLButtonElement).disabled).toBe(true)
  expect(writes()).toEqual([])
})

test("an endpoint given without its key stays keyless when another box is saved, until the key is chosen", async () => {
  const given: HubModelsReply = {
    ...HUB_MODELS,
    refused: [],
    endpoints: [lentEndpoint({ assigned: true, assigned_keyless: true }), lentEndpoint({ class: "embeddings", name: "local-embed", keyed: false })],
  }
  const { writes } = await mount(({ path }) => (path === hubModelsPath(GPU) ? Response.json(given) : undefined))
  const row = (endpoint: string) => document.querySelector<HTMLElement>(`[data-testid="node-hub-model"][data-endpoint="${endpoint}"]`)!
  const box = (endpoint: string) => row(endpoint).querySelector<HTMLButtonElement>('[role="checkbox"]')!

  expect(testId("node-hub-model-keyless", row("decisions/judge"))?.textContent).toContain(LENT_WITHOUT_KEY)
  await click(box("embeddings/local-embed"))
  await click(testId("save-hub-models"))
  await click(within(row("decisions/judge"), LEND_THE_KEY))
  expect(testId("node-hub-model-key-chosen", row("decisions/judge"))?.textContent).toBe(KEY_ON_SAVE)
  await click(testId("save-hub-models"))

  expect(writes().map(({ body }) => body)).toEqual([
    { assigned: [{ class: "decisions", name: "judge", keyless: true }, { class: "embeddings", name: "local-embed", keyless: true }] },
    { assigned: [{ class: "decisions", name: "judge" }] },
  ])
})

test.each([
  [true, KEY_HINTS.newOrReference],
  [false, KEY_HINTS.new],
])("a new endpoint's key hint offers references only on a node that reads them: %p", (references, hint) => {
  expect(keyHint({ kind: "new", preset: VOYAGE }, VOYAGE, references)).toBe(hint)
})

const LISTING_OPERATIONS = [...OPERATIONS, MODELS_AVAILABLE_OPERATION]
const SUGGESTED = { id: "embed-large", suggested: true, widths: [256, 1024] }
const OTHER = { id: "chat-small", suggested: false, widths: [] }
const LISTED = { outcome: "listed", models: [SUGGESTED, OTHER] }
const LIST_REASON = "the server answered HTTP 401 when asked for its models"
const UNLISTED = "my-own-model"
const lists = ({ path }: Sent) => (path === availablePath(GPU, "embeddings", LOCAL.name) ? Response.json(LISTED) : undefined)
const options = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')]
const option = (text: string) => options().find((shown) => shown.textContent?.includes(text)) ?? null
const expanded = (id = "model-model") => testId(id)?.getAttribute("aria-expanded")
const hintOf = (id: string) => document.getElementById(testId(id)!.getAttribute("aria-describedby")!)?.textContent
const valueOf = (id: string) => (testId(id) as HTMLInputElement).value
const asks = (sent: Sent[]) => sent.filter(({ path }) => path.endsWith("/available"))

async function press(id: string, key: string) {
  const event = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })
  await act(async () => void testId(id)!.dispatchEvent(event))
  await settled()
  return event
}

test("the model field asks the saved endpoint's server once opened, lists the suggested models first, and a pick clears a width the model lacks", async () => {
  const { sent, writes } = await mount((request) => lists(request) ?? savesLocal(request), LISTING_OPERATIONS, () => ({ ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [{ ...LOCAL, dimensions: 512 }] } }))
  await menuAction(card("local"), "model-edit")
  expect(asks(sent)).toEqual([])
  expect(expanded()).toBe("false")

  await click(testId("model-model"))
  expect(asks(sent)).toEqual([{ path: availablePath(GPU, "embeddings", "local"), method: "POST", ifMatch: null, body: { protocol: "openai", base_url: LOCAL.base_url, model: "" } }])
  expect(options().map((shown) => shown.textContent)).toEqual(["embed-large256, 1024 dimensions", "chat-small"])
  const other = option(OTHER.id)!.closest('[role="group"]')!
  expect(document.getElementById(other.getAttribute("aria-labelledby")!)?.textContent).toBe(OTHER_MODELS)
  await click(option(SUGGESTED.id))
  expect([valueOf("model-model"), valueOf("model-dimensions"), expanded()]).toEqual([SUGGESTED.id, "", "false"])

  await click(testId("model-dimensions"))
  await click(option("1024"))
  await click(testId("model-model"))
  await click(testId("model-save"))
  expect(asks(sent)).toHaveLength(1)
  expect(writes().at(-1)?.body).toEqual({ protocol: "openai", base_url: LOCAL.base_url, model: SUGGESTED.id, dimensions: 1024 })
})

test("typing filters the list, the arrow keys and Enter pick, and Escape closes only the list", async () => {
  await mount(lists, LISTING_OPERATIONS)
  await menuAction(card("local"), "model-edit")
  await click(testId("model-model"))

  await type("model-model", "chat")
  expect(options().map((shown) => shown.textContent)).toEqual([OTHER.id])
  await press("model-model", "ArrowDown")
  expect(testId("model-model")?.getAttribute("aria-activedescendant")).toBe(option(OTHER.id)!.id)
  expect((await press("model-model", "Enter")).defaultPrevented).toBe(true)
  expect(valueOf("model-model")).toBe(OTHER.id)

  await press("model-model", "ArrowDown")
  expect(expanded()).toBe("true")
  await press("model-model", "Escape")
  expect(expanded()).toBe("false")
  expect(testId("model-dialog")).not.toBeNull()
  await press("model-model", "Escape")
  expect(testId("model-dialog")).toBeNull()
})

test("a typed name the server does not list saves as typed", async () => {
  const { writes } = await mount((request) => lists(request) ?? savesLocal(request), LISTING_OPERATIONS)
  await menuAction(card("local"), "model-edit")
  await click(testId("model-model"))
  await type("model-model", UNLISTED)
  expect(options()).toEqual([])
  await click(testId("model-save"))

  expect((writes().at(-1)?.body as EndpointDraft).model).toBe(UNLISTED)
})

test.each([
  ["a server that did not answer", () => Response.json({ outcome: "failed", reason: LIST_REASON }), LIST_REASON],
  ["a node that refuses", () => Response.json({ error: "x", kind: "key_required" }, { status: 422 }), KEY_FOR_NEW_ADDRESS],
])("%s shows why, typing still works, and Try again asks again", async (_, refuse, reason) => {
  let failing = true
  const { sent } = await mount((request) => (request.path.endsWith("/available") && failing ? refuse() : lists(request)), LISTING_OPERATIONS)
  await menuAction(card("local"), "model-edit")
  await click(testId("model-model"))

  expect(hintOf("model-model")).toBe(reason)
  await type("model-model", UNLISTED)
  expect(valueOf("model-model")).toBe(UNLISTED)
  expect(asks(sent)).toHaveLength(1)
  failing = false
  await click(testId("model-list-retry"))
  expect(asks(sent)).toHaveLength(2)
  expect(hintOf("model-model")).toBe(MODEL_LIST_HINT)
  expect(testId("model-list-retry")).toBeNull()
})

test("a node that cannot list models keeps the plain field and is not asked", async () => {
  const { sent } = await mount()
  await menuAction(card("local"), "model-edit")
  await click(testId("model-model"))
  await type("model-model", UNLISTED)

  expect(testId("model-model")?.getAttribute("role")).toBeNull()
  expect(hintOf("model-model")).toBe(MODEL_HINT)
  expect(asks(sent)).toEqual([])
})

test("a new endpoint asks only once it has an address, under a name no endpoint holds, and drops the answer for an older address", async () => {
  const answers: ((response: Response) => void)[] = []
  const { sent } = await mount(({ path }) => (path.endsWith("/available") ? new Promise<Response>((resolve) => answers.push(resolve)) : undefined), LISTING_OPERATIONS, () => ({ ...REPLY, embeddings: { ...REPLY.embeddings, endpoints: [{ ...LOCAL, name: "new-endpoint" }] } }))
  await click(testId("models-add-embeddings"))
  await click(testId("model-preset-custom"))
  await click(testId("model-model"))
  expect(hintOf("model-model")).toBe(URL_NEEDED_TO_LIST)
  expect(asks(sent)).toEqual([])

  const reopen = async (url: string) => {
    await act(async () => testId("model-model")!.dispatchEvent(new FocusEvent("focusout", { bubbles: true })))
    await type("model-base-url", url)
    await click(testId("model-model"))
  }
  await reopen("https://old.example/v1")
  await reopen("https://new.example/v1")
  const asked = (url: string) => ({ path: availablePath(GPU, "embeddings", "new-endpoint-2"), method: "POST", ifMatch: null, body: { protocol: "openai", base_url: url, model: "" } })
  expect(asks(sent)).toEqual([asked("https://old.example/v1"), asked("https://new.example/v1")])

  await act(async () => answers[0]!(Response.json(LISTED)))
  await settled()
  expect(options()).toEqual([])
  expect(hintOf("model-model")).toBe(LISTING_MODELS)
  await act(async () => answers[1]!(Response.json({ outcome: "listed", models: [OTHER] })))
  await settled()
  expect(options().map((shown) => shown.textContent)).toEqual([OTHER.id])
})

const IMAGE_OPERATIONS = [...OPERATIONS, IMAGE_MODELS_READ_OPERATION, IMAGE_MODELS_WRITE_OPERATION]
const SUNBURST = { model: "openai/sunburst", label: "Sunburst", backend: "OpenAI", price: "$0.04 an image", login_hint: null }
const FLUX = { model: "bfl/flux", label: "FLUX", backend: "Black Forest Labs", price: null, login_hint: "Set BFL_API_KEY" }
const FOUND = { model: "openai/found", label: "found", backend: "OpenAI", price: null, login_hint: null }
const IMAGES: ImageModelsReply = { picked: null, in_use: { model: SUNBURST.model, source: "automatic" }, choices: [SUNBURST, FLUX] }
const IMAGE_FAILURE = { backend: "xAI", reason: "could not reach the server" }

/** Answers for a node whose image model is `IMAGES` until one is picked. */
function serveImages({ path, method, body }: Sent) {
  if (path === availableImagesPath(GPU)) return Response.json({ choices: [FOUND], failures: [IMAGE_FAILURE] })
  if (path !== imageModelsPath(GPU)) return undefined
  const picked = method === "PUT" ? (body as { model: string | null }).model : null
  return Response.json(picked === null ? IMAGES : { ...IMAGES, picked, in_use: { model: picked, source: "picked" } })
}

test("the image model shows why it is in use, and its list adds what the services answer once opened", async () => {
  const { sent } = await mount(serveImages, IMAGE_OPERATIONS)
  expect(testId("image-model-in-use")?.textContent).toContain(SUNBURST.label)
  expect(testId("image-model-in-use")?.textContent).toContain(IMAGE_SOURCES.automatic)
  expect(valueOf("image-model-field")).toBe(DEFAULT_IMAGE)
  expect(asks(sent)).toEqual([])

  await click(testId("image-model-field"))
  expect(asks(sent)).toHaveLength(1)
  expect([...document.querySelectorAll('[role="group"]')].map((group) => group.textContent)).toEqual([
    `${SUNBURST.backend}${SUNBURST.label}${SUNBURST.price}${FOUND.label}`,
    `${FLUX.backend}${FLUX.label}${FLUX.login_hint}`,
  ])
  expect(options()[0]?.textContent).toContain(DEFAULT_IMAGE)
  expect(testId("image-model-status")?.textContent).toBe(imagesNotListed(IMAGE_FAILURE.backend, IMAGE_FAILURE.reason))
})

test("an image model saves as it is picked, and Default hands the choice back", async () => {
  const { sent, writes } = await mount(serveImages, IMAGE_OPERATIONS)
  const puts = () => writes().filter(({ method }) => method === "PUT")
  await click(testId("image-model-field"))
  await type("image-model-field", "missing")
  expect(testId("image-model-status")?.textContent).toBe(NO_IMAGE_MATCH)
  await type("image-model-field", "found")
  await press("image-model-field", "Enter")
  expect(valueOf("image-model-field")).toBe(FOUND.label)
  expect(testId("image-model-in-use")?.textContent).toContain(IMAGE_SOURCES.picked)

  await click(testId("image-model-field"))
  await click(option(DEFAULT_IMAGE))
  expect(valueOf("image-model-field")).toBe(DEFAULT_IMAGE)
  expect(puts()).toEqual([FOUND.model, null].map((model) => ({ path: imageModelsPath(GPU), method: "PUT", ifMatch: null, body: { model } })))
  expect(asks(sent)).toHaveLength(1)
})

test("the second image pick waits for the first to save and stays on the page", async () => {
  const first = Promise.withResolvers<void>()
  const picks: unknown[] = []
  await mount((request) => {
    if (request.method === "PUT") {
      picks.push(request.body)
      if (picks.length === 1) return first.promise.then(() => serveImages(request)!)
    }
    return serveImages(request)
  }, IMAGE_OPERATIONS)
  for (const choice of [SUNBURST, FOUND]) {
    await click(testId("image-model-field"))
    await click(option(choice.label))
  }
  expect(picks).toEqual([{ model: SUNBURST.model }])
  await act(async () => first.resolve())
  expect(picks).toEqual([{ model: SUNBURST.model }, { model: FOUND.model }])
  expect(valueOf("image-model-field")).toBe(FOUND.label)
})

test("an image pick the node refuses says why and leaves the model as it was", async () => {
  const refusal = "This node has no image backend by that name"
  await mount((request) => (request.method === "PUT" ? Response.json({ error: refusal, kind: "unknown_image_backend" }, { status: 422 }) : serveImages(request)), IMAGE_OPERATIONS)
  await click(testId("image-model-field"))
  await click(option(FLUX.label))

  expect(testId("image-model-failed")?.textContent).toBe(refusal)
  expect(valueOf("image-model-field")).toBe(DEFAULT_IMAGE)
})

test.each([
  ["no service is signed in", [FLUX], NO_IMAGE_SERVICE],
  ["the chosen model's service is gone", [SUNBURST, FLUX], IMAGE_SERVICE_GONE],
])("a node that can make no images says that %s", async (_, choices, said) => {
  await mount(({ path }) => (path === imageModelsPath(GPU) ? Response.json({ picked: null, in_use: null, choices }) : undefined), IMAGE_OPERATIONS)

  expect(testId("image-model-none")?.textContent).toBe(said)
})

test("the image model is read-only without the write operation, and absent and unread without the read one", async () => {
  await mount(serveImages, [...OPERATIONS, IMAGE_MODELS_READ_OPERATION])
  expect(testId("image-model-in-use")).not.toBeNull()
  expect(testId("image-model-field")).toBeNull()
  for (const root of mounted.splice(0)) act(() => root.unmount())

  const { sent } = await mount(serveImages)
  expect(testId("models-images")).toBeNull()
  expect(sent.some(({ path }) => path === imageModelsPath(GPU))).toBe(false)
})
