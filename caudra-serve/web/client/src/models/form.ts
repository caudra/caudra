import { Refused } from "@/lib/api"
import type { OptionGroup } from "@/lib/options"
import type { AvailableImages, ClassReply, Endpoint, EndpointDraft, ImageChoice, ImageModelsReply, KeyState, Lapsed, ListedModel, ModelClass, Preset, Tested, UsageProvider } from "@/models/api"
import type { Applies } from "@/settings/api"

const STALE_STATUS = 412
const KEY_REQUIRED_KIND = "key_required"
const PLAIN_HTTP_KIND = "plain_http"
const NUMERIC_LOOPBACK = /^(127(\.\d{1,3}){3}|\[::1\])$/
const MAX_DIMENSIONS = 65_536
const MAX_NAME_LENGTH = 64
const ENDPOINT_NAME = /^[a-z0-9][a-z0-9_-]*$/
/** The name a new endpoint's server is asked for its models under, whatever the name field holds so far. */
const UNSAVED_NAME = "new-endpoint"
/** The image model field's value for the default, which no model takes. */
export const DEFAULT_IMAGE_VALUE = ""

export const CLASS_TITLES: Record<ModelClass, string> = { decisions: "Decision models", embeddings: "Embedding models" }
export const CLASS_DETAILS: Record<ModelClass, string> = {
  decisions: "The decision engine asks one of these to judge Auto mode's tool calls and to answer decide() and rerank().",
  embeddings: "One of these turns text into vectors for this node.",
}
export const CLASS_EMPTY: Record<ModelClass, string> = {
  decisions: "No decision model yet, so this node's decision engine stays off.",
  embeddings: "No embedding model yet, so nothing on this node turns text into vectors.",
}
export const KEY_LABELS: Record<KeyState, string> = { stored: "Key saved", env: "Key from environment", hub: "Key leased from hub", lease_ended: "Lease ended", none: "No key" }
/** Whether `endpoint` is the one chosen for its class: the same name from the same source. */
export const isChosen = (reply: ClassReply, endpoint: Endpoint) => reply.active === endpoint.name && (reply.active_source ?? "own") === endpoint.source
/** Why a class is off although a model is chosen for it. */
export const LAPSED_NOTICES: Record<Lapsed["reason"], (name: string) => string> = {
  lease_ended: (name) => `Off: the hub's key lease for ${name} ended, so the node uses none of these models until the hub lends the key again.`,
  missing: (name) => `Off: ${name} is chosen, but neither this node nor its hub defines it any more. Choose another model, or Off.`,
  name_taken: (name) => `Off: ${name} was chosen from the hub, but this node now has a model of its own named ${name}, so it uses neither. Choose one, or Off.`,
}
/** Whether the node can use `endpoint`, one the hub lends, as soon as it is chosen. */
export const usableLent = (endpoint: Endpoint) => endpoint.source === "hub" && endpoint.problem === null && endpoint.key !== "lease_ended"
/** The lent models a class offers while none is chosen for it. */
export const lentOffers = (reply: ClassReply) => (reply.active === null ? reply.endpoints.filter(usableLent) : [])
/** The model a class uses now, or null while it is off. */
export const inUse = (reply: ClassReply) => (reply.lapsed === undefined ? reply.active : null)
export const LENT_OFFERS: Record<ModelClass, string> = {
  decisions: "The hub lends a decision model this node can use. The decision engine stays off until you choose one.",
  embeddings: "The hub lends an embedding model this node can use. Nothing turns text into vectors until you choose one.",
}
export const lentUseLabel = (name: string) => `Use ${name}`
export const switchOffer = (current: string, name: string) => `The hub now lends ${name}. Switch from ${current} to ${name}?`
export const keepLabel = (current: string) => `Keep ${current}`
export const SAVED = "Saved."
export const NOW_IN_USE = "Now in use."
export const TURNED_OFF = "Turned off."
export const REMOVED = "Removed."
export const RENAMED = "Renamed."
/** When the node picks a change up, said after what changed, or nothing when it does at once. */
export const WHEN_APPLIED: Record<Applies, string | null> = {
  now: null,
  new_session: "New sessions pick it up, and a terminal session does after /reload.",
  restart: "The node picks it up after a restart.",
}
export const changedNotice = (changed: string, applies: Applies) => [changed, WHEN_APPLIED[applies]].filter((part) => part !== null).join(" ")
export const MODELS_DETAIL = "The models this node calls for decisions, embeddings, and images. Their keys never come back to this page."
export const OFF = "Off"
export const IN_USE = "In use"
/** On a chosen endpoint the class does not use now, which the class's notice explains. */
export const CHOSEN_BUT_OFF = "Chosen, off"
export const FROM_HUB = "From hub"
export const NAME_EMPTY = "Enter a name."
export const NAME_TAKEN = "Another model here has this name."
export const NAME_RULES = "Start with a lowercase letter or digit, then use lowercase letters, digits, hyphens, or underscores, up to 64 characters."
export const LENT_NAME_TAKEN = "The hub lends a model by this name. Choose another name."
export const NEW_NAME = "New name"
export const renameTitle = (name: string) => `Rename ${name}`
export const RENAME_DETAIL = "Its saved key moves to the new name. If it is in use, it stays in use."
export const nodesFollow = (nodes: number) =>
  nodes === 1
    ? "1 node borrows this model from this hub. It keeps the model under the new name, in use if it was."
    : `${nodes} nodes borrow this model from this hub. They keep the model under the new name, in use where it was.`
export const MODEL_EMPTY = "Enter the model's name."
export const URL_NEEDED_TO_LIST = "Enter the base URL to see the models its server lists."
export const OTHER_MODELS = "Other models"
export const DEFAULT_IMAGE = "Default"
export const DEFAULT_IMAGE_DETAIL = "The model caudra.toml names, else the default of the first signed-in service"
export const IMAGE_SOURCES: Record<NonNullable<ImageModelsReply["in_use"]>["source"], string> = {
  picked: "Picked here or in /model",
  configured: "Set by [images] model in caudra.toml",
  automatic: "Default of the first signed-in service",
}
export const NO_IMAGE_SERVICE = "No image service is signed in, so this node cannot make images."
export const IMAGE_SERVICE_GONE = "The chosen image model names a service this node does not have. Choose another model."
export const imagesNotListed = (backend: string, reason: string) => `${backend} did not list its models: ${reason}`
export const URL_EMPTY = "Enter the address its API answers at."
export const URL_INVALID = "Use an http:// or https:// address with no user name, password, query, or fragment."
export const DIMENSIONS_INVALID = `Enter a whole number from 1 to ${MAX_DIMENSIONS}, or leave it empty.`
export const referenceHint = (reference: string) => `Reads ${reference} on the node. Leave empty to keep it.`
export const KEY_FOR_NEW_ADDRESS = "Enter the key for this address, or check that it takes none. The saved key only goes to the address it was saved for."
export const CONSENT_NEEDED = "Check this box to use an http:// address on another machine."
export const STALE_MODELS = "This node's models changed since this page read them, so nothing was saved. The page now shows them as they are."
export const STALE_FORM = "This node's models changed after this form opened, so nothing was saved. Reload to see the latest."
export const USAGE_PROVIDER_LABEL = "Count usage under"
export const USAGE_PROVIDER_HINT = "Usage lists this model's spend under the provider and adds it to the provider's total. Automatic uses the preset's provider, else the one at the same address."
const UNGROUPED_NAME = "Model endpoints"
const BY_ADDRESS = "by address"

/** Where a test stands: running, answered, or refused before it reached the endpoint. */
export type TestState = { state: "testing" } | { state: "done"; tested: Tested } | { state: "refused"; message: string }

/** The form's fields, as the user types them. */
export interface EndpointFields {
  name: string
  protocol: string
  baseUrl: string
  model: string
  dimensions: string
  key: string
  allowHttp: boolean
  /** Saves it with no key, deleting the saved one. */
  keyless: boolean
  /** The provider its spend counts under, empty to infer it. */
  usageProvider: string
}

/** Where the list of models a draft's server serves stands. `blocked`: not asked, because the form lacks what `message` names. */
export type ListState = { state: "asking" } | { state: "listed"; models: ListedModel[] } | { state: "failed"; message: string } | { state: "blocked"; message: string }

/** What the form edits: a new endpoint from `preset`, or none for a custom one, or the saved `endpoint`. */
export type FormTarget = { kind: "new"; preset: Preset | null } | { kind: "edit"; endpoint: Endpoint }

const PROTOCOL_LABELS: Record<string, string> = { typesafe: "TypeSafe", openai: "OpenAI", google: "Google", copilot: "GitHub Copilot" }
/** The protocol that sends the node's Copilot sign-in and never takes a key. */
const SIGNS_IN_PROTOCOL = "copilot"

export const protocolLabel = (protocol: string) => PROTOCOL_LABELS[protocol] ?? protocol

/** Whether an endpoint of `protocol` takes a key, rather than the node's Copilot sign-in. */
export const takesKey = (protocol: string) => protocol !== SIGNS_IN_PROTOCOL

/** The host an address sends to, or the address itself when it does not parse. */
export function hostOf(url: string): string {
  try {
    return new URL(url).host
  } catch {
    return url
  }
}

/** Whether two base URLs name one server, a trailing slash aside, as the node compares them. */
export function sameUrl(first: string, second: string): boolean {
  try {
    const [a, b] = [new URL(first.trim()), new URL(second.trim())]
    return a.origin === b.origin && a.pathname.replace(/\/+$/, "") === b.pathname.replace(/\/+$/, "")
  } catch {
    return false
  }
}

/** Whether `url` sends in plain HTTP to a host other than numeric loopback, which needs consent. */
export function needsConsent(url: string): boolean {
  try {
    const parsed = new URL(url.trim())
    return parsed.protocol === "http:" && !NUMERIC_LOOPBACK.test(parsed.hostname)
  } catch {
    return false
  }
}

/** Why `url` cannot be an endpoint's address, or null when it may be one. */
export function urlProblem(url: string): string | null {
  const given = url.trim()
  if (given === "") return URL_EMPTY
  try {
    const parsed = new URL(given)
    const clean = parsed.username === "" && parsed.password === "" && parsed.search === "" && parsed.hash === "" && !/[?#]$/.test(given)
    return (parsed.protocol === "https:" || parsed.protocol === "http:") && clean ? null : URL_INVALID
  } catch {
    return URL_INVALID
  }
}

function dimensionsProblem(text: string): string | null {
  if (text.trim() === "") return null
  const width = Number(text)
  return Number.isInteger(width) && width >= 1 && width <= MAX_DIMENSIONS ? null : DIMENSIONS_INVALID
}

/** A name for a new endpoint from `preset`, the preset's own unless another endpoint holds it. */
export function freeName(base: string, taken: readonly string[]): string {
  if (!taken.includes(base)) return base
  for (let suffix = 2; ; suffix++) if (!taken.includes(`${base}-${suffix}`)) return `${base}-${suffix}`
}

/** The form's fields for `target`. A custom endpoint starts on the first of the class's `protocols`. */
export function fieldsOf(target: FormTarget, taken: readonly string[], protocols: readonly string[]): EndpointFields {
  if (target.kind === "edit") {
    const { endpoint } = target
    return { name: endpoint.name, protocol: endpoint.protocol, baseUrl: endpoint.base_url ?? "", model: endpoint.model, dimensions: endpoint.dimensions?.toString() ?? "", key: "", allowHttp: endpoint.allow_http, keyless: endpoint.api_key_text === "" && endpoint.key === "none", usageProvider: endpoint.usage_provider ?? "" }
  }
  const { preset } = target
  return {
    name: preset === null ? "" : freeName(preset.name, taken),
    protocol: preset?.protocol ?? protocols[0] ?? "",
    baseUrl: preset?.base_url ?? "",
    model: preset?.model ?? "",
    dimensions: "",
    key: "",
    allowHttp: false,
    keyless: false,
    usageProvider: "",
  }
}

export type FieldProblems = Partial<Record<"name" | "baseUrl" | "model" | "dimensions" | "allowHttp", string>>

/** What keeps `fields` from saving, by field. The node checks them again. */
export function problemsOf(fields: EndpointFields, target: FormTarget, taken: readonly string[]): FieldProblems {
  const name = fields.name.trim()
  const problems: FieldProblems = {}
  if (target.kind === "new" && name === "") problems.name = NAME_EMPTY
  else if (target.kind === "new" && taken.includes(name)) problems.name = NAME_TAKEN
  const url = urlProblem(fields.baseUrl)
  if (url !== null) problems.baseUrl = url
  else if (needsConsent(fields.baseUrl) && !fields.allowHttp) problems.allowHttp = CONSENT_NEEDED
  if (fields.model.trim() === "") problems.model = MODEL_EMPTY
  const dimensions = dimensionsProblem(fields.dimensions)
  if (dimensions !== null) problems.dimensions = dimensions
  return problems
}

/** Why the node would refuse `name` as the new name of its own endpoint `from` among its class's `endpoints`,
 * null when it takes it or the name stays the same. */
export function renameProblem(name: string, from: string, endpoints: readonly Endpoint[]): string | null {
  if (name === from) return null
  if (name === "") return NAME_EMPTY
  if (name.length > MAX_NAME_LENGTH || !ENDPOINT_NAME.test(name)) return NAME_RULES
  const holder = endpoints.find((endpoint) => endpoint.name === name)
  if (holder === undefined) return null
  return holder.source === "hub" ? LENT_NAME_TAKEN : NAME_TAKEN
}

/** The preset a target starts from, by its name for a saved endpoint. */
export function presetOf(target: FormTarget, presets: readonly Preset[]): Preset | null {
  return target.kind === "new" ? target.preset : (presets.find((preset) => preset.name === target.endpoint.preset) ?? null)
}

/** Whether the form asks for the base URL: a custom endpoint does, and a preset only when it runs on your own machine. */
export function asksBaseUrl(target: FormTarget, presets: readonly Preset[]): boolean {
  const preset = presetOf(target, presets)
  return preset === null || preset.keyless
}

/** Whether the form asks for a vector width: an embedding model whose server takes one. */
export function asksDimensions(kind: ModelClass, target: FormTarget, presets: readonly Preset[]): boolean {
  return kind === "embeddings" && (presetOf(target, presets)?.dimensions ?? true)
}

/** `countsUsage` says the node takes `usage_provider`: it then always gets one, `null` for Automatic, so a draft never keeps a provider the form cleared. An older node refuses the field. */
export function draftOf(fields: EndpointFields, target: FormTarget, kind: ModelClass, presets: readonly Preset[], countsUsage: boolean): EndpointDraft {
  const preset = presetOf(target, presets)
  const width = fields.dimensions.trim()
  return {
    protocol: fields.protocol,
    base_url: fields.baseUrl.trim(),
    model: fields.model.trim(),
    ...(asksDimensions(kind, target, presets) && width !== "" && { dimensions: Number(width) }),
    ...(needsConsent(fields.baseUrl) && { allow_http: fields.allowHttp }),
    ...(takesKey(fields.protocol) && (fields.keyless ? { keyless: true } : fields.key.trim() !== "" && { api_key: fields.key.trim() })),
    ...(target.kind === "new" && preset !== null && { preset: preset.name }),
    ...(countsUsage && { usage_provider: fields.usageProvider === "" ? null : fields.usageProvider }),
  }
}

/** The provider `fields` count their spend under when they name none: the preset's at its address, else the one the
 * node found for the saved address, null for none. Undefined at an address the node has not seen. */
export function defaultUsageProvider(fields: EndpointFields, target: FormTarget, presets: readonly Preset[]): string | null | undefined {
  const preset = presetOf(target, presets)
  if (preset !== null && sameUrl(fields.baseUrl, preset.base_url)) return preset.usage_provider ?? null
  if (target.kind === "edit" && target.endpoint.base_url !== null && sameUrl(fields.baseUrl, target.endpoint.base_url)) return target.endpoint.default_usage_provider ?? null
  return undefined
}

/** The automatic choice, naming the provider it picks. */
export function automaticUsageProvider(slug: string | null | undefined, providers: readonly UsageProvider[]): string {
  const picked = slug === undefined ? BY_ADDRESS : slug === null ? UNGROUPED_NAME : (providers.find((provider) => provider.slug === slug)?.name ?? slug)
  return `Automatic (${picked})`
}

/** Whether `fields` move a saved endpoint that has a key to another address, where that key never goes. */
export function movesKeyedEndpoint(fields: EndpointFields, target: FormTarget): boolean {
  if (target.kind !== "edit" || target.endpoint.key === "none") return false
  return target.endpoint.base_url === null || !sameUrl(fields.baseUrl, target.endpoint.base_url)
}

/** Why `fields` need a key, or to say they take none, before a test or a save, or null when they do not. */
export function keyNeededForTest(fields: EndpointFields, target: FormTarget): string | null {
  return takesKey(fields.protocol) && movesKeyedEndpoint(fields, target) && fields.key.trim() === "" && !fields.keyless ? KEY_FOR_NEW_ADDRESS : null
}

/** Why the server `fields` name is not asked for its models yet, or null when it may be. */
export function neededToList(fields: EndpointFields, target: FormTarget): string | null {
  if (urlProblem(fields.baseUrl) !== null) return URL_NEEDED_TO_LIST
  if (needsConsent(fields.baseUrl) && !fields.allowHttp) return CONSENT_NEEDED
  return keyNeededForTest(fields, target)
}

/** The draft that asks for the server's models: only what decides whom to ask and with which key. */
export const listDraftOf = (fields: EndpointFields, target: FormTarget, kind: ModelClass, presets: readonly Preset[]) =>
  draftOf({ ...fields, model: "", dimensions: "" }, target, kind, presets, false)

/** The name to ask for models under. For a new endpoint it is never the typed one, which may be blank, invalid, or
 * a saved endpoint's, whose key the node would then send. */
export const listNameOf = (target: FormTarget, taken: readonly string[]) => (target.kind === "edit" ? target.endpoint.name : freeName(UNSAVED_NAME, taken))

/** `models` as the model field offers them, the suggested ones first. */
export function modelGroups(models: readonly ListedModel[]): OptionGroup[] {
  const options = (suggested: boolean) =>
    models.filter((model) => model.suggested === suggested).map(({ id, widths }) => ({ value: id, label: id, ...(widths.length > 0 && { detail: `${widths.join(", ")} dimensions` }) }))
  return [{ options: options(true) }, { label: OTHER_MODELS, options: options(false) }]
}

/** `dimensions` once `model` is picked: cleared when the model reports its widths and it is not one of them. */
export const dimensionsFor = (model: ListedModel, dimensions: string) => (model.widths.length === 0 || model.widths.includes(Number(dimensions)) ? dimensions : "")

/** The image models `reply` offers and those `found` adds, each once. */
export function imageChoices(reply: ImageModelsReply, found: AvailableImages | null): ImageChoice[] {
  const known = new Set(reply.choices.map((choice) => choice.model))
  return [...reply.choices, ...(found?.choices.filter((choice) => !known.has(choice.model)) ?? [])]
}

/** `choices` as the image model field offers them: the default, then a group for each backend. */
export function imageGroups(choices: readonly ImageChoice[]): OptionGroup[] {
  const backends = [...new Set(choices.map((choice) => choice.backend))]
  return [
    { options: [{ value: DEFAULT_IMAGE_VALUE, label: DEFAULT_IMAGE, detail: DEFAULT_IMAGE_DETAIL }] },
    ...backends.map((backend) => ({
      label: backend,
      options: choices
        .filter((choice) => choice.backend === backend)
        .map(({ model, label, price, login_hint }) => ({ value: model, label, detail: [price, login_hint].filter((part) => part !== null).join(" · ") })),
    })),
  ]
}

const kindOf = (error: unknown) => (error instanceof Refused ? (error.details as { kind?: unknown } | undefined)?.kind : undefined)

/** Whether the node refused a write because its models changed after the revision it carried. */
export const refusedStale = (error: unknown) => error instanceof Refused && error.status === STALE_STATUS

/** What the page says of a refused write or test. */
export function refusalOf(error: unknown): string {
  if (refusedStale(error)) return STALE_MODELS
  if (kindOf(error) === KEY_REQUIRED_KIND) return KEY_FOR_NEW_ADDRESS
  return error instanceof Error ? error.message : String(error)
}

/** Whether the node refused an address because it needs consent to plain HTTP. */
export const refusedPlainHttp = (error: unknown) => kindOf(error) === PLAIN_HTTP_KIND

/** One line on what a passed test saw, naming the configured model. */
export function passedText(tested: Extract<Tested, { outcome: "passed" }>): string {
  const answered = `${tested.model} answered in ${tested.latency_ms} ms`
  return tested.width === null ? answered : `${answered} with ${tested.width} dimensions`
}

/** The presets whose label, name or host hold every word of `query`. */
export function matchingPresets(presets: readonly Preset[], query: string): Preset[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return presets.filter((preset) => {
    const named = `${preset.label} ${preset.name} ${hostOf(preset.base_url)}`.toLowerCase()
    return words.every((word) => named.includes(word))
  })
}
