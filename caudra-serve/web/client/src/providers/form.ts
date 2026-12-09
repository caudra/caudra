import type { FormBody, Provider, ProviderField, ProviderSchema, Reasoning } from "@/providers/api"

export type Value = string | boolean | number | Reasoning[]
export type Values = Record<string, Value | undefined>
export interface ProviderDraft {
  fields: Values
  purposes: Record<string, string[]>
  defaults: Values
  models: (Values & { id: string })[]
  key: string | null | undefined
}

export function fromDefinition(def: Provider["definition"]): ProviderDraft {
  const { purposes, model_defaults, models, ...fields } = def ?? {}
  return {
    fields: Object.fromEntries(Object.entries(fields).flatMap(([name, value]) => value == null ? [] : [[name, value]])),
    purposes: Object.fromEntries(Object.entries(purposes ?? {}).map(([key, prefixes]) => [key, typeof prefixes === "string" ? [prefixes] : prefixes])),
    defaults: model_defaults ?? {}, models: models ?? [], key: undefined,
  }
}

export const applicable = (fields: ProviderField[], kind: Provider["kind"]) => fields.filter((field) => field.applies_to === "both" || field.applies_to === (kind === "builtin" ? "builtin" : "custom"))
export const effective = (model: Values, defaults: Values, name: string) => model[name] ?? defaults[name]
export const keyChange = (text: string) => text === "" || text === "<hidden>" ? undefined : text

export function toBody(draft: ProviderDraft, schema: ProviderSchema, kind: Provider["kind"]): FormBody {
  const select = (values: Values, fields: ProviderField[]) => Object.fromEntries(applicable(fields, kind).flatMap(({ name }) => values[name] === undefined || values[name] === "" ? [] : [[name, values[name]]]))
  const defaults = select(draft.defaults, schema.model)
  return {
    ...select(draft.fields, schema.provider),
    ...(draft.key !== undefined && applicable(schema.provider, kind).some(({ name }) => name === "api_key") ? { api_key: draft.key } : {}),
    purposes: Object.fromEntries(Object.entries(draft.purposes).filter(([, prefixes]) => prefixes.length)),
    model_defaults: Object.keys(defaults).length ? defaults : null,
    models: draft.models.map((row) => ({ ...select(row, schema.model), id: row.id })),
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
