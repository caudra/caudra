import { expect, test } from "bun:test"

import { HIDDEN_API_KEY, providersClient, type Provider, type ProviderField, type ProviderSchema, type Reasoning } from "@/providers/api"
import { effective, envName, fromDefinition, isWholeReference, keyChange, keyState, originReview, rebaseDraft, toBody } from "@/providers/form"
import { providerRefusal } from "@/providers/text"
import { testNodeId } from "@/test/ids"

const field = (name: string, applies_to: ProviderField["applies_to"] = "both"): ProviderField => ({ name, applies_to, type: "string", default: "", description: "", choices: [], min: null, max: null, secret: false })
const schema: ProviderSchema = { provider: [field("protocol", "custom"), field("api_key"), field("display_name")], model: [field("context_window"), field("supports_pdf", "custom"), field("reasoning_options", "custom")], model_entry: [field("id")], purposes: [field("best")] }
const definition: NonNullable<Provider["definition"]> = { display_name: "Gateway", protocol: "openai", base_url: null, api_key_env: null, default_model: null, discover_models: false, purposes: { best: "large" }, model_defaults: { context_window: 1234, supports_pdf: true }, models: [{ id: "large", supports_pdf: false }] }
const entry: Provider = { slug: "gateway", kind: "custom", definition, display_name: "Gateway", hub: null, written: true, references: [], toml: null, problems: [], api_key: "unset", saved_provider_accounts: false }

test("rows inherit only absent fields and never write a displayed default into the row", () => {
  const draft = fromDefinition(definition)
  expect(effective(draft.models[0], draft.defaults, "context_window")).toBe(1234)
  expect(effective(draft.models[0], draft.defaults, "supports_pdf")).toBe(false)
  const body = toBody(draft, schema, entry)
  expect(body.models).toEqual(definition.models)
  expect(body.purposes).toEqual({ best: ["large"] })
})

test("the reasoning ladder keeps order, optional bounds and explicit none separate from inherit", () => {
  const options: Reasoning[] = [{ type: "toggle" }, { type: "effort", values: ["low", "high"] }, { type: "budget_tokens", min: 0, max: 4096 }, { type: "budget_tokens" }]
  for (const value of [undefined, [], options]) {
    const draft = fromDefinition({ ...definition, model_defaults: { reasoning_options: options }, models: [{ id: "a", reasoning_options: value }] })
    expect(effective(draft.models[0], draft.defaults, "reasoning_options")).toEqual(value ?? options)
    expect(toBody(draft, schema, entry).models?.[0]).toEqual(value === undefined ? { id: "a" } : { id: "a", reasoning_options: value })
  }
})

test("form saves never echo a placeholder, and only an explicit removal sends null", () => {
  const draft = fromDefinition(null)
  for (const text of ["", HIDDEN_API_KEY, "   "]) expect(toBody({ ...draft, key: keyChange(text) }, schema, entry)).not.toHaveProperty("api_key")
  expect(toBody({ ...draft, key: keyChange("test-key") }, schema, entry).api_key).toBe("test-key")
  expect(toBody({ ...draft, key: null }, schema, entry).api_key).toBeNull()
})

test("built-ins send only provider and model fields the schema marks as applicable", () => {
  const body = toBody(fromDefinition(definition), schema, { ...entry, kind: "builtin" })
  expect(body).not.toHaveProperty("protocol")
  expect(body.model_defaults).toEqual({ context_window: 1234 })
  expect(body.models).toEqual([{ id: "large" }])
})

test("reload overlays local field changes, including unsetting an inherited override, on new server values", () => {
  const base = fromDefinition(definition)
  const fresh = fromDefinition({ ...definition, display_name: "Renamed", model_defaults: { supports_pdf: false, context_window: 65000 }, models: [{ id: "large", supports_pdf: true }, { id: "small" }] })
  const local = { ...base, key: "unsaved", defaults: { ...base.defaults, context_window: undefined }, models: [{ ...base.models[0], context_window: 2048 }] }
  const merged = rebaseDraft(base, local, fresh)
  expect(merged.fields.display_name).toBe("Renamed")
  expect(merged.defaults).toEqual({ supports_pdf: false })
  expect(merged.key).toBe("unsaved")
  expect(merged.models).toEqual([{ id: "large", supports_pdf: true, context_window: 2048 }, { id: "small" }])
})

test("editing a known field preserves newer definition, default and model fields on the wire", async () => {
  const newer = { ...definition, future: null, model_defaults: { future: [0, false], context_window: 1234 }, models: [{ id: "a", future: { label: "", limit: null }, reasoning_options: [{ type: "toggle", future: true }] }] }
  let sent
  const client = providersClient(async (_url, init) => {
    if (init?.method !== "PUT") return Response.json({ revision: "first", providers: [{ ...entry, definition: newer }] })
    sent = JSON.parse(String(init.body))
    return Response.json({ revision: "next", created: false })
  }, { getItem: () => null, setItem: () => {}, removeItem: () => {} })
  const node = testNodeId("newer")
  const [loaded] = (await client.list(node)).providers
  const draft = fromDefinition(loaded.definition)
  draft.defaults.context_window = 4321
  await client.save(node, loaded.slug, "first", toBody(draft, schema, loaded))
  expect(sent).toMatchObject({ future: null, model_defaults: { ...newer.model_defaults, context_window: 4321 }, models: newer.models })
})

test("origin review compares scheme, host and effective port, not the URL path", () => {
  const loaded: Provider = { ...entry, definition: { ...definition, base_url: "https://example.com/v1" }, api_key: "set" }
  const draft = fromDefinition(loaded.definition)
  draft.fields.base_url = "https://EXAMPLE.com:443/v2"
  expect(originReview(loaded, draft).blocked).toBe(false)
  for (const url of ["http://example.com/v1", "https://other.example/v1", "https://example.com:8443/v1"]) {
    draft.fields.base_url = url
    expect(originReview(loaded, draft).blocked).toBe(true)
    for (const key of [null, "replacement"]) expect(originReview(loaded, { ...draft, key }).blocked).toBe(false)
  }
  expect(originReview({ ...loaded, api_key: "unset" }, draft).blocked).toBe(false)
})

test.each([
  ["a custom provider keeping its key variable", { ...entry, definition: { ...definition, api_key_env: "GATEWAY_KEY" } }, true],
  ["a built-in, which always reads its variable", { ...entry, kind: "builtin" as const }, true],
  ["a custom provider without a key variable", entry, false],
])("moving %s to a new origin asks for consent", (_name, loaded, asks) => {
  const draft = fromDefinition(loaded.definition!)
  draft.fields.base_url = "https://new.example/v1"
  expect(originReview(loaded, draft).credentials).toBe(asks)
  draft.credentialsOrigin = "https://new.example"
  expect(originReview(loaded, draft).blocked).toBe(false)
})

test.each<[string, Provider, string | null | undefined, boolean]>([
  ["a custom provider reading its default variable", { ...entry, api_key_text: null }, undefined, true],
  ["a custom provider with a key written, which reads no variable", { ...entry, api_key: "set", api_key_text: null }, "replacement", false],
  ["a custom provider keeping its written key, which reads no variable", { ...entry, api_key: "set", api_key_text: null }, undefined, false],
  ["a custom provider with no key", { ...entry, api_key_text: "" }, undefined, false],
  ["a built-in with no key", { ...entry, kind: "builtin", api_key_text: "" }, undefined, false],
  ["a provider keeping its variable reference", { ...entry, api_key: "reference", api_key_text: "{env:GATEWAY_KEY}" }, undefined, true],
  ["a provider naming another variable", { ...entry, api_key: "reference", api_key_text: "{env:GATEWAY_KEY}" }, "{env:OTHER_KEY}", false],
  ["a provider removing its variable reference for the default one", { ...entry, api_key: "reference", api_key_text: "{env:GATEWAY_KEY}" }, null, true],
  ["a provider choosing no key", { ...entry, api_key_text: null }, "", false],
  ["a custom provider with no key taking its default variable", { ...entry, api_key_text: "" }, null, true],
  ["a built-in naming another variable, which still reads its own", { ...entry, kind: "builtin", api_key: "reference", api_key_text: "{env:GATEWAY_KEY}" }, "{env:OTHER_KEY}", true],
  ["a built-in with a key written, which still reads its own variable", { ...entry, kind: "builtin", api_key: "set", api_key_text: null }, "replacement", true],
])("moving %s to a new origin asks for consent as the node does", (_name, loaded, key, asks) => {
  const draft = { ...fromDefinition(loaded.definition), key }
  draft.fields.base_url = "https://new.example/v1"
  expect(originReview(loaded, draft).credentials).toBe(asks)
})

test.each<[string, Provider, boolean]>([
  ["a key written out", { ...entry, api_key: "set", api_key_text: null }, true],
  ["a file reference", { ...entry, api_key: "reference", api_key_text: "{file:~/gateway.key}" }, true],
  ["a variable reference", { ...entry, api_key: "reference", api_key_text: "{env:GATEWAY_KEY}" }, false],
  ["no key", { ...entry, api_key_text: "" }, false],
])("moving %s to a new origin asks for a key decision as the node does", (_name, loaded, asks) => {
  const draft = fromDefinition(loaded.definition)
  draft.fields.base_url = "https://new.example/v1"
  draft.credentialsOrigin = "https://new.example"
  expect(originReview(loaded, draft).key).toBe(asks)
  expect(originReview(loaded, { ...draft, key: "" }).blocked).toBe(false)
})

test("no key sends a blank key, and the node's empty key text reads as none", () => {
  expect(toBody({ ...fromDefinition(definition), key: "" }, schema, entry).api_key).toBe("")
  expect(keyState({ ...entry, api_key_text: "" })).toBe("none")
  expect(keyState({ ...entry, api_key: "reference", api_key_text: "{env:GATEWAY_KEY}" })).toBe("reference")
  expect(keyState(entry)).toBe("unset")
})

test.each<[string, string | null, boolean]>([
  ["{env:GATEWAY_KEY}", "GATEWAY_KEY", true],
  [" {file:~/gateway.key}", null, true],
  ["sk-{env:GATEWAY_KEY}", null, false],
  ["sk-test", null, false],
  ["{env:GATEWAY_KEY}secret-suffix", null, false],
  ["{file:~/gateway.key}{env:GATEWAY_KEY}", null, false],
  ["{file: gateway.key}", null, false],
  ["{file:~/{env:USER}/gateway.key}", null, true],
])("%p names the variable %p and shows as a reference: %p", (text, variable, shown) => {
  expect(envName(text)).toBe(variable)
  expect(isWholeReference(text)).toBe(shown)
})

test("saved credentials require consent for this origin even with a replacement key", () => {
  const loaded = { ...entry, saved_provider_accounts: true }
  const draft = fromDefinition(definition)
  draft.fields.base_url = "https://new.example/v2"
  expect(originReview(loaded, { ...draft, key: "replacement" }).blocked).toBe(true)
  draft.credentialsOrigin = "https://new.example"
  expect(originReview(loaded, draft).blocked).toBe(false)
  expect(toBody(draft, schema, loaded).keep_credentials_for_new_origin).toBe(true)
  expect(originReview({ ...loaded, api_key: "set" }, draft).blocked).toBe(true)
  draft.fields.base_url = "https://other.example/v2"
  expect(originReview(loaded, draft).blocked).toBe(true)
  expect(toBody(draft, schema, loaded)).not.toHaveProperty("keep_credentials_for_new_origin")
})

test("provider refusal messages explain key, size and lending problems", () => {
  expect(providerRefusal("key_for_old_origin")).toContain("old address")
  expect(providerRefusal("too_large")).toContain("too large")
  expect(providerRefusal("hidden_key")).toContain("hidden placeholder")
  for (const [code, detail] of Object.entries({ invalid_models: "too many models", invalid_model_fields: "out of range", invalid_purposes: "fast or best", invalid_default_model: "default model", invalid_definition: "field", reference: "variable or a file" })) {
    expect(providerRefusal("unlendable", code)).toContain(detail)
  }
})
