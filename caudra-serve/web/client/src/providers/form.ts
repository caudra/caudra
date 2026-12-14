import { HIDDEN_API_KEY, type FormBody, type Provider, type ProviderField, type ProviderSchema, type Reasoning } from "@/providers/api"

const ENV_REFERENCE = /^\{env:([^{}]+)\}$/
const ENV_NAME = String.raw`[^\s{}=\0]+`
const WHOLE_ENV_REFERENCE = new RegExp(String.raw`^\{env:${ENV_NAME}\}$`)
const WHOLE_FILE_REFERENCE = new RegExp(String.raw`^\{file:((?:[^{}\0]|\{env:${ENV_NAME}\})+)\}$`)

export type Value = string | boolean | number | Reasoning[]
export type Values = Record<string, unknown> & { reasoning_options?: Reasoning[] }
export interface ProviderDraft {
  fields: Values
  purposes: Record<string, string[]>
  defaults: Values
  models: (Values & { id: string })[]
  key: string | null | undefined
  credentialsOrigin?: string
}

export function fromDefinition(def: Provider["definition"]): ProviderDraft {
  if (!def) return { fields: {}, purposes: {}, defaults: {}, models: [], key: undefined }
  const { purposes, model_defaults, models, api_key: _key, keep_credentials_for_new_origin: _ack, ...fields } = def
  return {
    fields,
    purposes: Object.fromEntries(Object.entries(purposes).map(([key, prefixes]) => [key, typeof prefixes === "string" ? [prefixes] : prefixes])),
    defaults: model_defaults ?? {}, models, key: undefined,
  }
}

const applies = (field: ProviderField, kind: Provider["kind"]) => field.applies_to === "both" || field.applies_to === (kind === "builtin" ? "builtin" : "custom")
export const applicable = (fields: ProviderField[], kind: Provider["kind"]) => fields.filter((field) => applies(field, kind))
export function fieldValue(values: Values, name: string): Value | undefined {
  if (name === "reasoning_options") return values.reasoning_options
  const value = values[name]
  return typeof value === "string" || typeof value === "number" || typeof value === "boolean" ? value : undefined
}
export const effective = (model: Values, defaults: Values, name: string) => fieldValue(model, name) ?? fieldValue(defaults, name)
export const keyChange = (text: string) => !text.trim() || text.trim() === HIDDEN_API_KEY ? undefined : text

/** `NAME` of a whole `{env:NAME}`, else null. */
export const envName = (key: string) => ENV_REFERENCE.exec(key.trim())?.[1] ?? null
/** Whether `text` is one whole `{env:NAME}` or `{file:PATH}` and nothing else, as the node reads one, so showing it
 * shows no part of a key. */
export function isWholeReference(text: string) {
  const key = text.trim()
  const path = WHOLE_FILE_REFERENCE.exec(key)?.[1]
  return WHOLE_ENV_REFERENCE.test(key) || (path !== undefined && path.trim() === path)
}

export type KeyState = Provider["api_key"] | "none"
/** What `entry` writes as its `api_key`. `none` is `""`, which nodes answer as unset with an empty `api_key_text`. */
export const keyState = (entry: Provider): KeyState => entry.api_key_text === "" ? "none" : entry.api_key

/** Whether `entry` still reads a variable after the draft's key change, as the node counts it: the same whole
 * `{env:NAME}` as before, or its fallback, which a built-in reads beside any key but `""` and a custom provider only
 * with no `api_key`. An older node, which answers no `api_key_text`, names the variable in `api_key_env`, and a
 * built-in there always reads one. */
function readsVariable(entry: Provider, draft: ProviderDraft) {
  if (entry.api_key_text === undefined) {
    const variable = draft.fields.api_key_env
    return entry.kind === "builtin" || (typeof variable === "string" && variable === entry.definition?.api_key_env)
  }
  const before = entry.api_key_text
  const after = draft.key === undefined ? before : draft.key
  const none = draft.key === undefined ? entry.api_key === "unset" && before === null : draft.key === null
  const named = before === null ? null : envName(before)
  const kept = named !== null && after !== null && envName(after) === named
  const fallback = entry.kind === "builtin" ? after?.trim() !== "" : none
  return kept || fallback
}

function origin(url: unknown) {
  if (typeof url !== "string") return null
  try { return new URL(url).origin } catch { return null }
}

export function originReview(entry: Provider, draft: ProviderDraft) {
  const address = origin(draft.fields.base_url)
  const changed = address !== null && address !== origin(entry.definition?.base_url)
  const written = entry.api_key === "set" || (entry.api_key === "reference" && typeof entry.api_key_text === "string" && envName(entry.api_key_text) === null)
  const key = changed && written
  const credentials = changed && (entry.saved_provider_accounts || readsVariable(entry, draft))
  const confirmed = credentials && address === draft.credentialsOrigin
  return { address, key, credentials, confirmed, blocked: (key && draft.key === undefined) || (credentials && !confirmed) }
}

export function toBody(draft: ProviderDraft, schema: ProviderSchema, entry: Provider): FormBody {
  const { kind } = entry
  const select = (values: Values, fields: ProviderField[]) => {
    const excluded = new Set(fields.filter((f) => !applies(f, kind)).map((f) => f.name))
    return Object.fromEntries(Object.entries(values).filter(([name, value]) => value !== undefined && !excluded.has(name)))
  }
  const defaults = select(draft.defaults, schema.model)
  return {
    ...select(draft.fields, schema.provider),
    ...(draft.key !== undefined && applicable(schema.provider, kind).some(({ name }) => name === "api_key") ? { api_key: draft.key } : {}),
    ...(originReview(entry, draft).confirmed ? { keep_credentials_for_new_origin: true } : {}),
    purposes: Object.fromEntries(Object.entries(draft.purposes).filter(([, prefixes]) => prefixes.length)),
    model_defaults: Object.keys(defaults).length ? defaults : null,
    models: draft.models.map((row) => ({ ...select(row, [...schema.model, ...schema.model_entry]), id: row.id })),
  }
}

const equal = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b)
/** Apply locally changed fields to the fresh definition, matching model rows by id. */
export function rebaseDraft(base: ProviderDraft, local: ProviderDraft, fresh: ProviderDraft): ProviderDraft {
  const merge = <T>(was: Record<string, T>, edited: Record<string, T>, read: Record<string, T>) => {
    const result = { ...read }
    for (const key of new Set([...Object.keys(was), ...Object.keys(edited)])) {
      if (!equal(was[key], edited[key])) {
        if (edited[key] === undefined) delete result[key]
        else result[key] = edited[key]
      }
    }
    return result
  }
  const before = new Map(base.models.map((row) => [row.id, row]))
  const edited = new Map(local.models.map((row) => [row.id, row]))
  const read = new Set(fresh.models.map((row) => row.id))
  const models = fresh.models.flatMap((row) => {
    const change = edited.get(row.id)
    if (!change) return before.has(row.id) ? [] : [row]
    return [{ ...merge(before.get(row.id) ?? {}, change, row), id: row.id }]
  })
  models.push(...local.models.filter((row) => !read.has(row.id) && !equal(before.get(row.id), row)))
  return {
    fields: merge(base.fields, local.fields, fresh.fields), purposes: merge(base.purposes, local.purposes, fresh.purposes),
    defaults: merge(base.defaults, local.defaults, fresh.defaults), models, key: local.key,
  }
}
