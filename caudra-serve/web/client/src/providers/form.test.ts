import { expect, test } from "bun:test"

import type { Provider, ProviderField, ProviderSchema, Reasoning } from "@/providers/api"
import { effective, fromDefinition, keyChange, rebaseDraft, toBody } from "@/providers/form"

const field = (name: string, applies_to: ProviderField["applies_to"] = "both"): ProviderField => ({ name, applies_to, type: "string", default: "", description: "", choices: [], min: null, max: null, secret: false })
const schema: ProviderSchema = { provider: [field("protocol", "custom"), field("api_key"), field("display_name")], model: [field("context_window"), field("supports_pdf", "custom"), field("reasoning_options", "custom")], model_entry: [field("id")], purposes: [field("best")] }
const definition: NonNullable<Provider["definition"]> = { display_name: "Gateway", protocol: "openai", base_url: null, api_key_env: null, default_model: null, discover_models: false, purposes: { best: "large" }, model_defaults: { context_window: 1234, supports_pdf: true }, models: [{ id: "large", supports_pdf: false }] }

test("rows inherit only absent fields and never write a displayed default into the row", () => {
  const draft = fromDefinition(definition)
  expect(effective(draft.models[0], draft.defaults, "context_window")).toBe(1234)
  expect(effective(draft.models[0], draft.defaults, "supports_pdf")).toBe(false)
  const body = toBody(draft, schema, "custom")
  expect(body.models).toEqual(definition.models)
  expect(body.purposes).toEqual({ best: ["large"] })
})

test("the reasoning ladder keeps order, optional bounds and explicit none separate from inherit", () => {
  const options: Reasoning[] = [{ type: "toggle" }, { type: "effort", values: ["low", "high"] }, { type: "budget_tokens", min: 0, max: 4096 }, { type: "budget_tokens" }]
  for (const value of [undefined, [], options]) {
    const draft = fromDefinition({ ...definition, model_defaults: { reasoning_options: options }, models: [{ id: "a", reasoning_options: value }] })
    expect(effective(draft.models[0], draft.defaults, "reasoning_options")).toEqual(value ?? options)
    expect(toBody(draft, schema, "custom").models?.[0]).toEqual(value === undefined ? { id: "a" } : { id: "a", reasoning_options: value })
  }
})

test("form saves never echo a placeholder, and only an explicit removal sends null", () => {
  const draft = fromDefinition(null)
  for (const text of ["", "<hidden>"]) expect(toBody({ ...draft, key: keyChange(text) }, schema, "custom")).not.toHaveProperty("api_key")
  expect(toBody({ ...draft, key: keyChange("test-key") }, schema, "custom").api_key).toBe("test-key")
  expect(toBody({ ...draft, key: null }, schema, "custom").api_key).toBeNull()
})

test("built-ins send only provider and model fields the schema marks as applicable", () => {
  const body = toBody(fromDefinition(definition), schema, "builtin")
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
