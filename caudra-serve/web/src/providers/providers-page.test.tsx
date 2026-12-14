import { afterEach, expect, test } from "bun:test"
import { RouterContextProvider, createMemoryHistory } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { ProvidersPage } from "#web/providers/providers-page"
import { appRouter } from "#web/router"
import { useProviders, type ProviderManager } from "@/headless/use-providers"
import { nodePrefix, SELF_NODE, shortNodeId } from "@/lib/node"
import { FLEET_HUB_PROVIDER_ACCOUNTS_PATH } from "@/hub-provider-accounts/api"
import { usedBy } from "@/hub-provider-accounts/text"
import { providerAccountsPath, providerAccountsRefreshPath } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { KEY_FOR_OLD_ORIGIN, PROVIDER_SCHEMA_PATH, type Provider } from "@/providers/api"
import { nodesFollow, renameDetail, reservedText, SLUG_RULES, warningText } from "@/providers/rename"
import { keyStatus, P, providerRefusal, reasoningLabel } from "@/providers/text"
import { SAVE_BEFORE_RENAMING } from "@/provider-accounts/rename"
import { NODES_PATH } from "@/nodes/api"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const NODE = testNodeId("gpu")
const ACCEPTED = 202
const POOL = "provider-pool"
const PATH = `${nodePrefix(NODE)}/manage/providers`
const entries = (["custom", "builtin", "hub_defined"] as const).map((kind): Provider => ({
  kind, slug: kind, display_name: kind, toml: `[${kind}]\n`, api_key: "set", saved_provider_accounts: true, references: [], problems: [], written: kind === "custom", hub: kind === "hub_defined" ? "home" : null,
  definition: { display_name: kind, protocol: "openai", base_url: "https://example.com/v1", api_key_env: null, default_model: null, discover_models: false, models: [], purposes: {}, model_defaults: null },
}))
const field = (name: string) => ({ name, type: "string", default: "", description: `Help for ${name}`, choices: [], secret: name === "api_key", applies_to: "both", min: null, max: null })
const schema = { provider: ["display_name", "base_url", "api_key"].map(field), purposes: [], model: [field("reasoning_options")], model_entry: [field("id")] }
let root: Root
globalThis.IS_REACT_ACT_ENVIRONMENT = true
afterEach(() => { act(() => root.unmount()); document.body.replaceChildren() })

async function mount(ui: ReactNode, write?: (path: string, init?: RequestInit) => Response, node = NODE, read?: (path: string) => Response | Promise<Response> | undefined) {
  const store = createAppStore({
    fetch: async (url, init) => {
      const path = String(url)
      if (path === NODES_PATH) return Response.json([])
      if (path === providerAccountsRefreshPath(node)) return new Response(null, { status: ACCEPTED })
      if (init?.method && init.method !== "GET") return write!(path, init)
      if (path === capabilitiesPath(node)) return Response.json({ version: 1, operations: ["providers.read", "providers.write"] })
      if (path === `${nodePrefix(node)}/manage/providers`) return read?.(path) ?? Response.json({ providers: entries, revision: "first" })
      if (path === `${nodePrefix(node)}${PROVIDER_SCHEMA_PATH}`) return Response.json(schema)
      return read?.(path) ?? new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => null, setItem: () => {}, removeItem: () => {} }, openSocket: () => new Promise(() => {}), route: { read: () => null, write: () => {} }, schedule: queueMicrotask, newPromptId: () => crypto.randomUUID(), setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/nodes/${node}/providers`] }))
  await router.load()
  root = createRoot(document.body.appendChild(document.createElement("div")))
  await act(async () => root.render(<RouterContextProvider router={router}><StoreContext.Provider value={store}><TooltipProvider>{ui}</TooltipProvider></StoreContext.Provider></RouterContextProvider>))
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
}
const button = (parent: ParentNode, label: string) => [...parent.querySelectorAll("button")].find((b) => b.textContent === label)!
const click = (el: HTMLElement) => act(async () => el.click())
const fill = (input: HTMLInputElement, text: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
  input.dispatchEvent(new Event("input", { bubbles: true }))
})
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]')!
const row = (kind: string) => document.querySelector(`[data-provider="${kind}"]`)!
const openEditor = async (kind: string) => {
  await act(async () => { button(row(kind), kind === "hub_defined" ? P.view : P.edit).click(); await import("#web/providers/provider-editor") })
}

test.each(["own", "lend-only", "keyless", "signed_out", "hub_unreachable", "spent"])("this hub's provider tab counts %s accounts and distinct borrowers", async (kind) => {
  const cred = { ...PROVIDER.accounts[0]!, lend_only: kind === "lend-only", state: kind === "own" || kind === "lend-only" ? "low" : kind === "keyless" ? "signed_out" : kind }
  const fleet = { provider: "custom", provider_name: "custom", provider_account: "work", kind: kind === "keyless" ? "keyless" : "subscription", lend_only: true, leasable: true, nodes: [NODE], readings: [], switch_below: 5, prefer_below: 20 }
  await mount(<ProvidersPage node={SELF_NODE} />, undefined, SELF_NODE, (path) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json({ provider_accounts: [fleet, { ...fleet, provider_account: "home" }], refreshing: false })
    if (path === providerAccountsPath(SELF_NODE)) return Response.json({ providers: [{ ...PROVIDER, provider: "custom", accounts: [cred, { ...cred, lend_only: false, hub_provider_account: "borrowed" }] }] })
  })
  expect(row("custom").textContent).toContain(usedBy(kind === "own" || kind === "keyless", [shortNodeId(NODE)]))
})

test("each provider with accounts shows them on a card beside its definition, one with no definition too, and the rest stay in their groups", async () => {
  const pools = [{ ...PROVIDER, provider: "custom", name: "custom" }, { ...PROVIDER, provider: "lent", name: "Lent" }]
  await mount(<ProvidersPage node={SELF_NODE} />, undefined, SELF_NODE, (path) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json({ provider_accounts: [], refreshing: false })
    if (path === providerAccountsPath(SELF_NODE)) return Response.json({ providers: pools, revision: "r1" })
  })
  const custom = row("custom")
  expect(custom.getAttribute("data-testid")).toBe(POOL)
  expect(custom.textContent).toContain(P.custom)
  expect(custom.textContent).toContain(PROVIDER.accounts[0]!.name)
  expect(button(custom, P.edit)).toBeDefined()
  expect(button(custom, P.delete)).toBeDefined()
  expect(row("lent").getAttribute("data-testid")).toBe(POOL)
  expect(row("builtin").closest("section")?.getAttribute("aria-label")).toBe(P.builtin)
  expect(document.querySelector(`section[aria-label="${P.custom}"]`)).toBeNull()
  await openEditor("custom")
  expect(dialog().textContent).toContain(P.toml)
})

test("groups by source and opens the hub definition without write actions", async () => {
  await mount(<ProvidersPage node={NODE} />)
  for (const entry of entries) expect(row(entry.kind).closest("section")?.getAttribute("aria-label")).toBe(P[entry.kind])
  await openEditor("hub_defined")
  expect(dialog().textContent).toContain("Defined by home")
  expect(dialog().querySelector("fieldset")?.disabled).toBe(true)
  expect(button(dialog(), P.save)).toBeUndefined()
})

test("a refused deletion names the holders and leaves the provider in the list", async () => {
  await mount(<ProvidersPage node={NODE} />, () => Response.json({ error: "Still lent", kind: "lent", nodes: ["lab", "gpu"] }, { status: 409 }))
  await click(button(row("custom"), P.delete))
  await click(button(dialog(), P.delete))
  expect(dialog().querySelector('[role="alert"]')?.textContent).toContain("lab, gpu")
  await click(button(dialog(), P.cancel))
  expect(row("custom")).not.toBeNull()
})

test("switching to TOML asks before dropping unsaved form edits", async () => {
  await mount(<ProvidersPage node={NODE} />)
  await openEditor("custom")
  const input = dialog().querySelector("input")!
  await fill(input, "New name")
  const switchTab = () => act(async () => { button(dialog(), P.toml).dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })
  await switchTab()
  expect(document.body.textContent).toContain(P.discardDetail)
  await click(button(document, P.cancel))
  expect(input.value).toBe("New name")
  await switchTab()
  await act(async () => { button(document, P.confirmDiscard).click(); await import("#web/composer/paste-editor-body") })
  expect(document.querySelector(".cm-content")?.textContent).toContain("[custom]")
})

test("the hook sequences form, TOML and delete against each reply's revision and blocks writes after 412 until reload", async () => {
  let manager!: ProviderManager
  function Probe() { manager = useProviders(NODE); return null }
  const sent: string[] = []
  await mount(<Probe />, (path, init) => {
    sent.push(`${init?.method} ${path} ${new Headers(init?.headers).get("If-Match")}`)
    if (sent.length === 2) return Response.json({ kind: "stale", error: "changed" }, { status: 412 })
    return Response.json({ revision: String(sent.length), created: false, provider_accounts_deleted: 0 })
  })
  await act(async () => { await manager.save("custom", {}) })
  await act(async () => { await manager.saveToml("custom", "[custom]", false) })
  expect(manager.stale).toBe(true)
  await act(async () => { expect(await manager.remove("custom", false)).toBe(false); await manager.reload() })
  await act(async () => { await manager.saveToml("custom", "[custom]", false) })
  await act(async () => { await manager.remove("custom", true) })
  expect(sent).toEqual([`PUT ${PATH}/custom "first"`, `PUT ${PATH}/custom/toml "1"`, `PUT ${PATH}/custom/toml "first"`, `DELETE ${PATH}/custom "3"`])
  expect(manager.data?.revision).toBe("4")
})

test("a TOML save refused for keys at the old address offers consent and resends with it", async () => {
  let manager!: ProviderManager
  function Probe() { manager = useProviders(NODE); return null }
  const bodies: unknown[] = []
  await mount(<Probe />, (_path, init) => {
    bodies.push(JSON.parse(String(init?.body)))
    if (bodies.length === 1) return Response.json({ kind: KEY_FOR_OLD_ORIGIN, error: "moved", written_key: false, keys_elsewhere: true }, { status: 422 })
    return Response.json({ revision: "2", created: false })
  })
  await act(async () => { expect(await manager.saveToml("custom", "[custom]", false)).toBe(false) })
  expect(manager.keysElsewhere).toBe(true)
  await act(async () => { expect(await manager.saveToml("custom", "[custom]", true)).toBe(true) })
  expect(manager.keysElsewhere).toBe(false)
  expect(bodies).toEqual([{ toml: "[custom]" }, { toml: "[custom]", keep_credentials_for_new_origin: true }])
})

test("a new address requires a key decision and consent for saved credentials before saving", async () => {
  let sent
  await mount(<ProvidersPage node={NODE} />, (_path, init) => {
    sent = JSON.parse(String(init?.body))
    return Response.json({ error: "refused", kind: "unlendable", code: "invalid_model_fields" }, { status: 422 })
  })
  await openEditor("custom")
  const url = [...dialog().querySelectorAll("input")].find((i) => i.value === entries[0].definition?.base_url)!
  const save = button(dialog(), P.save)
  await fill(url, "https://example.com/v2")
  expect(save.disabled).toBe(false)
  expect(dialog().textContent).not.toContain(P.keepCredentials)
  await fill(url, "https://new.example/v2")
  expect(dialog().textContent).toContain(P.originKey)
  expect(dialog().textContent).toContain(P.keepCredentials)
  expect(save.disabled).toBe(true)
  await click(button(dialog(), P.removeKey))
  expect(save.disabled).toBe(true)
  await click(dialog().querySelector<HTMLElement>('[role="checkbox"]')!)
  expect(save.disabled).toBe(false)
  await fill(url, "https://new.example:8443/v2")
  expect(save.disabled).toBe(true)
  await click(dialog().querySelector<HTMLElement>('[role="checkbox"]')!)
  await click(save)
  expect(sent).toMatchObject({ base_url: url.value, api_key: null, keep_credentials_for_new_origin: true })
  expect(dialog().querySelector('[role="alert"]')?.textContent).toContain("a model option is out of range")
})

test("the key field shows a whole reference as written, shows one typed, and saves no key as a blank key", async () => {
  const reference = "{file:~/gateway.key}"
  const sent: unknown[] = []
  await mount(<ProvidersPage node={NODE} />, (_path, init) => {
    sent.push(JSON.parse(String(init?.body)))
    return Response.json({ revision: "second", created: false })
  }, NODE, (path) => path === PATH ? Response.json({ providers: [{ ...entries[0], api_key: "reference", api_key_text: reference }], revision: "first" }) : undefined)
  await openEditor("custom")
  expect(dialog().textContent).toContain(keyStatus("reference", reference))
  const key = dialog().querySelector<HTMLInputElement>('input[autocomplete="new-password"]')!
  expect(key.type).toBe("password")
  await fill(key, "{env:GATEWAY_KEY}")
  expect(key.type).toBe("text")
  await click(button(dialog(), P.noKey))
  expect(key.disabled).toBe(true)
  expect(dialog().textContent).toContain(P.noKeySaved)
  await click(button(dialog(), P.save))
  expect(sent).toEqual([expect.objectContaining({ api_key: "" })])
})

test.each<[string, Partial<Provider>, string, boolean, boolean]>([
  ["no key", { api_key: "unset", api_key_text: "" }, keyStatus("none"), true, false],
  ["none written", { api_key: "unset", api_key_text: null }, keyStatus("unset"), false, true],
  ["a key written on an older node, which reads a blank key as removing it", { api_key: "set" }, keyStatus("set"), true, false],
])("a provider with %s offers only the key choices that change it", async (_name, key, status, removes, sendsNone) => {
  await mount(<ProvidersPage node={NODE} />, undefined, NODE, (path) => path === PATH ? Response.json({ providers: [{ ...entries[0], ...key }], revision: "first" }) : undefined)
  await openEditor("custom")
  expect(dialog().textContent).toContain(status)
  expect(button(dialog(), P.removeKey) !== undefined).toBe(removes)
  expect(button(dialog(), P.noKey) !== undefined).toBe(sendsNone)
})

const RENAMED_TO = "lab"
const renameDialog = () => document.querySelector<HTMLElement>('[data-testid="rename-provider-dialog"]')
const openRename = async (slug: string) => click(row(slug).querySelector<HTMLElement>('[data-testid="rename-provider"]')!)
const renameTo = async (slug: string) => {
  await fill(renameDialog()!.querySelector<HTMLInputElement>('[data-testid="rename-provider-slug"]')!, slug)
  await click(renameDialog()!.querySelector<HTMLElement>('[data-testid="rename-provider-submit"]')!)
}

test("only a writable custom provider offers a rename", async () => {
  await mount(<ProvidersPage node={NODE} />)
  expect(row("custom").querySelector('[data-testid="rename-provider"]')).not.toBeNull()
  for (const kind of ["builtin", "hub_defined"]) expect(row(kind).querySelector('[data-testid="rename-provider"]')).toBeNull()
})

test("a renamed provider's dialog closes on Escape while the page reads the providers again", async () => {
  let renamed = false
  const warning = { kind: "env_name", from: "CUSTOM_API_KEY", to: "LAB_API_KEY", set: false } as const
  await mount(<ProvidersPage node={NODE} />, () => {
    renamed = true
    return Response.json({ revision: "second", slug: RENAMED_TO, warnings: [warning] })
  }, NODE, (path) => (renamed && path === PATH ? new Promise<Response>(() => undefined) : undefined))
  await openRename("custom")
  await renameTo(RENAMED_TO)
  expect(renameDialog()!.querySelector('[data-testid="rename-provider-warnings"]')).not.toBeNull()

  await act(async () => { document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })) })

  expect(renameDialog()).toBeNull()
})

test("a rename sends the new slug against the read revision and shows what to change by hand", async () => {
  const sent: string[] = []
  const warning = { kind: "env_name", from: "CUSTOM_API_KEY", to: "LAB_API_KEY", set: false } as const
  await mount(<ProvidersPage node={NODE} />, (path, init) => {
    sent.push(`${init?.method} ${path} ${new Headers(init?.headers).get("If-Match")} ${String(init?.body)}`)
    return Response.json({ revision: "second", slug: RENAMED_TO, warnings: [warning, { kind: "later" }] })
  })
  await openRename("custom")
  expect(renameDialog()!.textContent).toContain(renameDetail("custom"))
  expect(renameDialog()!.querySelector('[data-testid="rename-provider-nodes"]')).toBeNull()
  await renameTo(RENAMED_TO)
  expect(sent).toEqual([`POST ${PATH}/custom/rename "first" {"to":"${RENAMED_TO}"}`])
  const warnings = renameDialog()!.querySelector('[data-testid="rename-provider-warnings"]')!
  expect(warnings.querySelectorAll("li")).toHaveLength(1)
  expect(warnings.textContent).toContain(warningText(warning)!)
  await click(button(renameDialog()!, P.close))
  expect(renameDialog()).toBeNull()
})

test("renaming a provider the hub lends says its nodes follow", async () => {
  const lent = entries[0]!
  lent.lent_to = [testNodeId("one"), testNodeId("two")]
  try {
    await mount(<ProvidersPage node={NODE} />)
    await openRename(lent.slug)
    expect(renameDialog()!.querySelector('[data-testid="rename-provider-nodes"]')?.textContent).toBe(nodesFollow(lent.lent_to.length))
  } finally {
    delete lent.lent_to
  }
})

test.each(["provider_exists", "lent_provider", "partly_renamed"])("a %s refusal keeps the dialog open and says why", async (kind) => {
  await mount(<ProvidersPage node={NODE} />, () => Response.json({ error: "refused", kind }, { status: 409 }))
  await openRename("custom")
  await renameTo(RENAMED_TO)
  expect(renameDialog()!.querySelector('[data-testid="rename-provider-failure"]')?.textContent).toBe(providerRefusal(kind)!)
  expect(renameDialog()!.querySelector<HTMLButtonElement>('[data-testid="rename-provider-submit"]')!.disabled).toBe(false)
})

test.each([["switching", reservedText("switching")], ["builtin", P.taken], ["Lab", SLUG_RULES]])("the slug %p is refused before sending", async (slug, problem) => {
  await mount(<ProvidersPage node={NODE} />)
  await openRename("custom")
  await fill(renameDialog()!.querySelector<HTMLInputElement>('[data-testid="rename-provider-slug"]')!, slug)
  expect(renameDialog()!.querySelector('[data-testid="rename-provider-problem"]')?.textContent).toBe(problem)
  expect(renameDialog()!.querySelector<HTMLButtonElement>('[data-testid="rename-provider-submit"]')!.disabled).toBe(true)
})

test("unsaved account changes on the page hold a rename back", async () => {
  await mount(<ProvidersPage node={SELF_NODE} />, undefined, SELF_NODE, (path) => {
    if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json({ provider_accounts: [], refreshing: false })
    if (path === providerAccountsPath(SELF_NODE)) return Response.json({ providers: [{ ...PROVIDER, provider: "custom", name: "custom" }], revision: "r1" })
  })
  await click(row("custom").querySelector<HTMLInputElement>('[data-testid="strategy"] input:not(:checked)')!)
  await openRename("custom")
  await fill(renameDialog()!.querySelector<HTMLInputElement>('[data-testid="rename-provider-slug"]')!, RENAMED_TO)
  expect(renameDialog()!.textContent).toContain(SAVE_BEFORE_RENAMING)
  expect(renameDialog()!.querySelector<HTMLButtonElement>('[data-testid="rename-provider-submit"]')!.disabled).toBe(true)
})

test("default and per-model reasoning controls have distinct legends and associated help", async () => {
  await mount(<ProvidersPage node={NODE} />)
  await openEditor("custom")
  await click(button(dialog(), P.addModel))
  const groups = [...dialog().querySelectorAll("fieldset[aria-describedby]")]
  expect(groups.map((g) => g.querySelector("legend")?.textContent)).toEqual([reasoningLabel(P.defaults), reasoningLabel(P.modelValues)])
  for (const group of groups) expect(document.getElementById(group.getAttribute("aria-describedby")!)?.textContent).toBe(schema.model[0].description)
})
