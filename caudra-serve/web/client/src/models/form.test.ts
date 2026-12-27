import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import type { Endpoint, ImageChoice, Preset } from "@/models/api"
import {
  asksBaseUrl,
  asksDimensions,
  automaticUsageProvider,
  CONSENT_NEEDED,
  DEFAULT_IMAGE,
  defaultUsageProvider,
  dimensionsFor,
  draftOf,
  fieldsOf,
  freeName,
  imageChoices,
  imageGroups,
  KEY_FOR_NEW_ADDRESS,
  keyNeededForTest,
  LENT_NAME_TAKEN,
  listDraftOf,
  listNameOf,
  matchingPresets,
  modelGroups,
  NAME_EMPTY,
  NAME_RULES,
  NAME_TAKEN,
  needsConsent,
  neededToList,
  OTHER_MODELS,
  passedText,
  problemsOf,
  protocolLabel,
  refusalOf,
  refusedPlainHttp,
  renameProblem,
  sameUrl,
  STALE_MODELS,
  takesKey,
  URL_NEEDED_TO_LIST,
  type FormTarget,
} from "@/models/form"

const preset = (name: string, extra: Partial<Preset> = {}): Preset => ({
  name, label: name, protocol: "openai", base_url: `https://api.${name}.example/v1`, model: `${name}-embed`, key_url: null, keyless: false, dimensions: true, ...extra,
})
const OPENAI = preset("openai", { label: "OpenAI", key_url: "https://platform.openai.com/api-keys" })
const VOYAGE = preset("voyage", { label: "Voyage AI", dimensions: false })
const OLLAMA = preset("ollama", { label: "Ollama (local)", base_url: "http://127.0.0.1:11434/v1", keyless: true })
const PRESETS = [OPENAI, VOYAGE, OLLAMA]
const SAVED: Endpoint = {
  name: "openai", protocol: "openai", base_url: OPENAI.base_url, model: "text-embedding-3-small", dimensions: 512, key: "stored", allow_http: false, preset: "openai", source: "own", problem: null,
}
const edit: FormTarget = { kind: "edit", endpoint: SAVED }
const KEY = "sk-form-test-key"
const STALE_STATUS = 412
const INVALID_STATUS = 422

test("a new endpoint from a preset takes the preset's name, or the next free one", () => {
  expect(fieldsOf({ kind: "new", preset: OPENAI }, [], ["openai"]).name).toBe("openai")
  expect(freeName("openai", ["openai", "openai-2"])).toBe("openai-3")
})

test("a custom endpoint starts empty, on the class's first protocol", () => {
  expect(fieldsOf({ kind: "new", preset: null }, [], ["typesafe", "openai"])).toEqual({ name: "", protocol: "typesafe", baseUrl: "", model: "", dimensions: "", key: "", allowHttp: false, keyless: false, usageProvider: "" })
})

test.each([
  ["a hosted preset", false, { kind: "new", preset: OPENAI } as FormTarget],
  ["a local preset", true, { kind: "new", preset: OLLAMA } as FormTarget],
  ["a custom endpoint", true, { kind: "new", preset: null } as FormTarget],
  ["a saved hosted preset", false, edit],
])("the base URL shows for %s: %p", (_, shown, target) => {
  expect(asksBaseUrl(target, PRESETS)).toBe(shown)
})

test("Voyage takes no vector width, so its form never asks for one", () => {
  expect(asksDimensions("embeddings", { kind: "new", preset: VOYAGE }, PRESETS)).toBe(false)
  expect(asksDimensions("embeddings", { kind: "new", preset: OPENAI }, PRESETS)).toBe(true)
  expect(asksDimensions("decisions", { kind: "new", preset: null }, PRESETS)).toBe(false)
})

test.each([
  ["http://127.0.0.1:8080/v1", false],
  ["http://[::1]:8080/v1", false],
  ["http://localhost:8080/v1", true],
  ["http://100.64.0.2:8080/v1", true],
  ["https://api.example/v1", false],
])("plain HTTP to %s needs consent: %p", (url, needed) => {
  expect(needsConsent(url)).toBe(needed)
})

test("a remote plain HTTP address does not save until the user allows it, and the draft carries the consent", () => {
  const target: FormTarget = { kind: "new", preset: null }
  const fields = { ...fieldsOf(target, [], ["openai"]), name: "tunnel", baseUrl: "http://100.64.0.2:8080/v1", model: "decision-1" }

  expect(problemsOf(fields, target, [])).toEqual({ allowHttp: CONSENT_NEEDED })
  expect(draftOf({ ...fields, allowHttp: true }, target, "decisions", PRESETS, false)).toEqual({ protocol: "openai", base_url: "http://100.64.0.2:8080/v1", model: "decision-1", allow_http: true })
})

test("a new endpoint may not take a name another endpoint holds", () => {
  const target: FormTarget = { kind: "new", preset: OPENAI }
  expect(problemsOf({ ...fieldsOf(target, [], ["openai"]), name: "openai" }, target, ["openai"]).name).toBe(NAME_TAKEN)
})

test.each([
  ["the same name", "openai", null],
  ["a free name", "work-embed_2", null],
  ["nothing", "", NAME_EMPTY],
  ["capitals", "Work", NAME_RULES],
  ["a leading hyphen", "-work", NAME_RULES],
  ["a name too long", "a".repeat(65), NAME_RULES],
  ["the node's other endpoint", "voyage", NAME_TAKEN],
  ["the hub's endpoint", "hub-embed", LENT_NAME_TAKEN],
])("a rename to %s has the problem %p", (_, name, problem) => {
  const endpoints: Endpoint[] = [SAVED, { ...SAVED, name: "voyage" }, { ...SAVED, name: "hub-embed", source: "hub" }]
  expect(renameProblem(name, SAVED.name, endpoints)).toBe(problem)
})

test("a draft names its preset only when new, sends the key only when typed, and drops a width Voyage would refuse", () => {
  const voyage: FormTarget = { kind: "new", preset: VOYAGE }
  const fields = { ...fieldsOf(voyage, [], ["openai"]), dimensions: "256", key: ` ${KEY} ` }

  expect(draftOf(fields, voyage, "embeddings", PRESETS, false)).toEqual({ protocol: "openai", base_url: VOYAGE.base_url, model: VOYAGE.model, api_key: KEY, preset: "voyage" })
  expect(draftOf(fieldsOf(edit, [], ["openai"]), edit, "embeddings", PRESETS, false)).toEqual({ protocol: "openai", base_url: OPENAI.base_url, model: SAVED.model, dimensions: 512 })
})

test("a draft sends Automatic as null to a node that counts usage, and no usage provider to one that does not", () => {
  const custom: FormTarget = { kind: "new", preset: null }
  const fields = { ...fieldsOf(custom, [], ["openai"]), baseUrl: "http://127.0.0.1:8080/v1", model: "decision-1" }
  const named: FormTarget = { kind: "edit", endpoint: { ...SAVED, usage_provider: "ninfer" } }

  expect(draftOf(fields, custom, "decisions", PRESETS, true).usage_provider).toBeNull()
  expect(draftOf({ ...fields, usageProvider: "ninfer" }, custom, "decisions", PRESETS, true).usage_provider).toBe("ninfer")
  expect(draftOf({ ...fields, usageProvider: "ninfer" }, custom, "decisions", PRESETS, false)).not.toHaveProperty("usage_provider")
  expect(fieldsOf(named, [], ["openai"]).usageProvider).toBe("ninfer")
})

const PROVIDERS = [{ slug: "ninfer", name: "Ninfer 4090" }, { slug: "openai", name: "OpenAI" }]
const OPENAI_COUNTED = preset("openai", { usage_provider: "openai" })
const SAVED_COUNTED: FormTarget = { kind: "edit", endpoint: { ...SAVED, preset: null, base_url: "http://127.0.0.1:8080/v1", default_usage_provider: "ninfer" } }
const SAVED_UNCOUNTED: FormTarget = { kind: "edit", endpoint: { ...SAVED, preset: null, base_url: "http://127.0.0.1:9090/v1", default_usage_provider: null } }

test.each([
  ["a preset at its own address", { kind: "new", preset: OPENAI_COUNTED } as FormTarget, OPENAI_COUNTED.base_url, "Automatic (OpenAI)"],
  ["a saved address the node matched", SAVED_COUNTED, "http://127.0.0.1:8080/v1/", "Automatic (Ninfer 4090)"],
  ["a saved address nothing matched", SAVED_UNCOUNTED, "http://127.0.0.1:9090/v1", "Automatic (Model endpoints)"],
  ["an address the node has not seen", SAVED_COUNTED, "http://127.0.0.1:7070/v1", "Automatic (by address)"],
])("the automatic usage provider of %s", (_, target, baseUrl, label) => {
  const fields = { ...fieldsOf(target, [], ["openai"]), baseUrl }
  expect(automaticUsageProvider(defaultUsageProvider(fields, target, [OPENAI_COUNTED]), PROVIDERS)).toBe(label)
})

test("a test of a moved address asks for the key instead of sending the saved one there", () => {
  const fields = fieldsOf(edit, [], ["openai"])

  expect(keyNeededForTest(fields, edit)).toBeNull()
  expect(keyNeededForTest({ ...fields, baseUrl: `${OPENAI.base_url}/` }, edit)).toBeNull()
  expect(keyNeededForTest({ ...fields, baseUrl: "https://elsewhere.example/v1" }, edit)).toBe(KEY_FOR_NEW_ADDRESS)
  expect(keyNeededForTest({ ...fields, baseUrl: "https://elsewhere.example/v1", key: KEY }, edit)).toBeNull()
  expect(keyNeededForTest({ ...fields, baseUrl: "https://elsewhere.example/v1" }, { kind: "edit", endpoint: { ...SAVED, key: "none" } })).toBeNull()
})

test("a moved address saved without a key says so, and sends no key", () => {
  const moved = { ...fieldsOf(edit, [], ["openai"]), baseUrl: "https://elsewhere.example/v1", keyless: true }

  expect(keyNeededForTest(moved, edit)).toBeNull()
  expect(draftOf({ ...moved, key: KEY }, edit, "embeddings", PRESETS, false)).toEqual({ protocol: "openai", base_url: "https://elsewhere.example/v1", model: SAVED.model, dimensions: 512, keyless: true })
})

test("a saved endpoint with no key opens with no key chosen, and a typed reference goes as the key", () => {
  const keyless: FormTarget = { kind: "edit", endpoint: { ...SAVED, key: "none", api_key_text: "" } }

  expect(fieldsOf(keyless, [], ["openai"]).keyless).toBe(true)
  expect(fieldsOf(edit, [], ["openai"]).keyless).toBe(false)
  expect(draftOf({ ...fieldsOf(edit, [], ["openai"]), key: " {env:OPENAI_KEY} " }, edit, "embeddings", PRESETS, false).api_key).toBe("{env:OPENAI_KEY}")
})

test("a saved key beside api_key = \"\" opens as keyed, and an untouched save keeps it", () => {
  const stored: FormTarget = { kind: "edit", endpoint: { ...SAVED, key: "stored", api_key_text: "" } }
  const fields = fieldsOf(stored, [], ["openai"])

  expect(fields.keyless).toBe(false)
  expect(draftOf(fields, stored, "embeddings", PRESETS, false)).not.toHaveProperty("keyless")
})

test("a Copilot endpoint sends the node's sign-in, never a typed key, and asks for none when it moves", () => {
  const copilot = preset("copilot", { protocol: "copilot", base_url: "https://api.githubcopilot.com", model: "gpt-6-luna-decisions" })
  const target: FormTarget = { kind: "new", preset: copilot }
  const fields = { ...fieldsOf(target, [], ["copilot"]), key: KEY, keyless: true }
  const saved: FormTarget = { kind: "edit", endpoint: { ...SAVED, protocol: "copilot", base_url: copilot.base_url } }

  expect(protocolLabel("copilot")).toBe("GitHub Copilot")
  expect(takesKey("copilot")).toBe(false)
  expect(draftOf(fields, target, "decisions", [copilot], false)).toEqual({ protocol: "copilot", base_url: copilot.base_url, model: copilot.model, preset: "copilot" })
  expect(keyNeededForTest({ ...fieldsOf(saved, [], ["copilot"]), baseUrl: "https://api.business.githubcopilot.com" }, saved)).toBeNull()
})

test("a saved address the node hides is entered again, and its key never goes to the new one", () => {
  const hidden: FormTarget = { kind: "edit", endpoint: { ...SAVED, preset: null, base_url: null } }
  const fields = fieldsOf(hidden, [], ["openai"])

  expect(fields.baseUrl).toBe("")
  expect(keyNeededForTest({ ...fields, baseUrl: OPENAI.base_url }, hidden)).toBe(KEY_FOR_NEW_ADDRESS)
})

test("sameUrl ignores a trailing slash and nothing else", () => {
  expect(sameUrl("https://a.example/v1/", "https://a.example/v1")).toBe(true)
  expect(sameUrl("https://a.example/v1", "https://a.example/v2")).toBe(false)
})

test("the node's refusals read as the page says them", () => {
  const keyRequired = new Refused("x", INVALID_STATUS, { kind: "key_required" })
  const plainHttp = new Refused("Allow plain HTTP", INVALID_STATUS, { kind: "plain_http" })

  expect(refusalOf(new Refused("stale", STALE_STATUS))).toBe(STALE_MODELS)
  expect(refusalOf(keyRequired)).toBe(KEY_FOR_NEW_ADDRESS)
  expect(refusalOf(plainHttp)).toBe("Allow plain HTTP")
  expect(refusedPlainHttp(plainHttp)).toBe(true)
  expect(refusedPlainHttp(keyRequired)).toBe(false)
})

test("a passed test names the configured model, and the width of an embedding", () => {
  expect(passedText({ outcome: "passed", latency_ms: 42, model: "decision-1", width: null, probability: 0.97 })).toBe("decision-1 answered in 42 ms")
  expect(passedText({ outcome: "passed", latency_ms: 7, model: "nomic", width: 768, probability: null })).toBe("nomic answered in 7 ms with 768 dimensions")
})

test("the preset search matches label, name, and host", () => {
  expect(matchingPresets(PRESETS, "local").map(({ name }) => name)).toEqual(["ollama"])
  expect(matchingPresets(PRESETS, "api.voyage").map(({ name }) => name)).toEqual(["voyage"])
  expect(matchingPresets(PRESETS, "")).toHaveLength(PRESETS.length)
})

test("a list request carries only where to ask and the key, whatever model and width the form holds", () => {
  const custom: FormTarget = { kind: "new", preset: null }
  const fields = { ...fieldsOf(custom, [], ["openai"]), baseUrl: OPENAI.base_url, model: "half-typed", dimensions: "wide", key: KEY, usageProvider: "ninfer" }

  expect(listDraftOf(fields, custom, "embeddings", PRESETS)).toEqual({ protocol: "openai", base_url: OPENAI.base_url, model: "", api_key: KEY })
})

test("a new endpoint asks for models under a free name, and a saved one under its own", () => {
  const placeholder = listNameOf({ kind: "new", preset: null }, [])

  expect(renameProblem(placeholder, SAVED.name, [])).toBeNull()
  expect(listNameOf({ kind: "new", preset: null }, [placeholder])).toBe(`${placeholder}-2`)
  expect(listNameOf(edit, [SAVED.name])).toBe(SAVED.name)
})

test.each([
  ["a blank address", { baseUrl: " " }, URL_NEEDED_TO_LIST],
  ["an address that does not parse", { baseUrl: "api.example" }, URL_NEEDED_TO_LIST],
  ["plain HTTP without consent", { baseUrl: "http://100.64.0.2:8080/v1", key: KEY }, CONSENT_NEEDED],
  ["a moved address without a key", { baseUrl: "https://elsewhere.example/v1" }, KEY_FOR_NEW_ADDRESS],
  ["the saved address", {}, null],
])("the server of %s is asked for its models: %p", (_, changed, needed) => {
  expect(neededToList({ ...fieldsOf(edit, [], ["openai"]), ...changed }, edit)).toBe(needed)
})

test("suggested models come before a group of the others", () => {
  const groups = modelGroups([{ id: "chat", suggested: false, widths: [] }, { id: "embed", suggested: true, widths: [256, 1024] }])

  expect(groups.map(({ label, options }) => [label, options.map(({ value }) => value)])).toEqual([[undefined, ["embed"]], [OTHER_MODELS, ["chat"]]])
})

test.each([
  ["a width the model reports", [256, 1024], "256", "256"],
  ["a width it does not report", [256, 1024], "512", ""],
  ["any width when it reports none", [], "512", "512"],
])("picking a model with %s", (_, widths, before, after) => {
  expect(dimensionsFor({ id: "embed", suggested: true, widths }, before)).toBe(after)
})

const image = (model: string, backend: string, extra: Partial<ImageChoice> = {}): ImageChoice => ({ model, label: model, backend, price: null, login_hint: null, ...extra })

test("found image models join their service's group once, after the default", () => {
  const reply = { picked: null, in_use: null, choices: [image("a/one", "A", { price: "$1" }), image("b/two", "B", { login_hint: "Sign in" })] }
  const choices = imageChoices(reply, { choices: [image("a/new", "A"), image("a/one", "A")], failures: [] })

  expect(imageGroups(choices).map(({ label, options }) => [label, options.map((option) => option.label)])).toEqual([[undefined, [DEFAULT_IMAGE]], ["A", ["a/one", "a/new"]], ["B", ["b/two"]]])
  expect(imageGroups(choices).flatMap(({ options }) => options.slice(0, 1).map(({ detail }) => detail)).slice(1)).toEqual(["$1", "Sign in"])
})
