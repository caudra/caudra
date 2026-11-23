import type {
  ElicitationContentValue,
  ElicitationPropertySchema,
  ElicitationSchema,
  EnumOption,
} from "@agentclientprotocol/sdk"
import { brief, SHOWN_CHARS, SUMMARY_CHARS } from "@/chat/budget"

/** What a field holds while the user fills it: text for typed-in values,
 * a flag for a checkbox, and the picked values of a multi-select. Records
 * keyed by field name have no prototype, so a field named `__proto__` or
 * `constructor` is just another field. */
export type Draft = string | boolean | string[]
export type Drafts = Record<string, Draft>
export type FormContent = Record<string, ElicitationContentValue>

export type Control =
  | { kind: "text"; minLength: number | null; maxLength: number | null; format: string | null }
  | { kind: "number"; integer: boolean; minimum: number | null; maximum: number | null }
  | { kind: "boolean" }
  | { kind: "choice"; options: EnumOption[] }
  | { kind: "choices"; options: EnumOption[]; minItems: number | null; maxItems: number | null }

export interface Field {
  name: string
  title: string
  description: string | null
  required: boolean
  control: Control
  initial: Draft
}

export type Submission = { content: FormContent } | { errors: Record<string, string> }

/** A field's title as a form shows it: whole, up to a page. */
export const fieldLabel = (field: Field) => brief(field.title, SHOWN_CHARS)

/** An option's title as a form shows it: whole, up to a page. An option with
 * no title of its own is labelled by its value, which can be any size, so it
 * shows only the start. */
export const optionLabel = (option: EnumOption) =>
  brief(option.title, option.title === option.const ? SUMMARY_CHARS : SHOWN_CHARS)

const REQUIRED = "Required"
const NOT_A_NUMBER = "Enter a number"
const NOT_WHOLE = "Enter a whole number"
const NOT_AN_OPTION = "Pick one of the options"

type Loose = Record<string, unknown>

/** An empty record keyed by field name. */
export function byField<T>(): Record<string, T> {
  return Object.create(null) as Record<string, T>
}

/** `drafts` with `name` set to `draft`. */
export function withDraft(drafts: Drafts, name: string, draft: Draft): Drafts {
  const next = Object.assign(byField<Draft>(), drafts)
  next[name] = draft
  return next
}

const numberOr = (value: unknown): number | null => (typeof value === "number" ? value : null)
const stringOr = (value: unknown): string | null => (typeof value === "string" ? value : null)

function enumOptions(values: unknown): EnumOption[] | null {
  return Array.isArray(values) && values.every((value) => typeof value === "string")
    ? values.map((value) => ({ const: value, title: value }))
    : null
}

function titledOptions(values: unknown): EnumOption[] | null {
  return Array.isArray(values) &&
    values.every((value) => typeof value === "object" && value !== null && typeof value.const === "string")
    ? values.map((value: Loose) => ({ const: value.const as string, title: stringOr(value.title) ?? (value.const as string) }))
    : null
}

function controlOf(property: Loose): Control {
  switch (property.type) {
    case "integer":
    case "number":
      return {
        kind: "number",
        integer: property.type === "integer",
        minimum: numberOr(property.minimum),
        maximum: numberOr(property.maximum),
      }
    case "boolean":
      return { kind: "boolean" }
    case "array": {
      const items = (typeof property.items === "object" && property.items !== null ? property.items : {}) as Loose
      const options = titledOptions(items.anyOf) ?? enumOptions(items.enum) ?? []
      return { kind: "choices", options, minItems: numberOr(property.minItems), maxItems: numberOr(property.maxItems) }
    }
    default: {
      const options = titledOptions(property.oneOf) ?? enumOptions(property.enum)
      return options
        ? { kind: "choice", options }
        : { kind: "text", minLength: numberOr(property.minLength), maxLength: numberOr(property.maxLength), format: stringOr(property.format) }
    }
  }
}

const offers = (options: EnumOption[], value: unknown) => options.some((option) => option.const === value)

/** The value a field starts from: the schema's default when the field could
 * hold it, so a default outside the options is never sent unseen. */
function initialOf(control: Control, fallback: unknown): Draft {
  switch (control.kind) {
    case "boolean":
      return typeof fallback === "boolean" ? fallback : false
    case "choice":
      return offers(control.options, fallback) ? (fallback as string) : ""
    case "choices":
      return Array.isArray(fallback) ? fallback.filter((value) => offers(control.options, value)) : []
    case "number":
      return typeof fallback === "number" ? String(fallback) : ""
    default:
      return typeof fallback === "string" ? fallback : ""
  }
}

/** The form's fields in the schema's order, each with its control and the
 * value it starts from: the schema's default, or empty. */
export function fieldsOf(schema: ElicitationSchema): Field[] {
  const required = new Set(schema.required ?? [])
  return Object.entries(schema.properties ?? {}).map(([name, property]: [string, ElicitationPropertySchema]) => {
    const loose = property as Loose
    const control = controlOf(loose)
    return {
      name,
      title: stringOr(loose.title) ?? name,
      description: stringOr(loose.description),
      required: required.has(name),
      control,
      initial: initialOf(control, loose.default),
    }
  })
}

export function draftsOf(fields: Field[]): Drafts {
  const drafts = byField<Draft>()
  for (const field of fields) {
    drafts[field.name] = field.initial
  }
  return drafts
}

/** The value a field sends, `undefined` when it sends none, or why it cannot. */
function valueOf(field: Field, draft: Draft): { value?: ElicitationContentValue; error?: string } {
  const { control } = field
  if (control.kind === "boolean") {
    return { value: draft === true }
  }
  if (control.kind === "choices") {
    const picked = Array.isArray(draft) ? draft : []
    if (!picked.every((value) => offers(control.options, value))) {
      return { error: NOT_AN_OPTION }
    }
    if (control.minItems !== null && picked.length < control.minItems) {
      return { error: `Pick at least ${control.minItems}` }
    }
    if (control.maxItems !== null && picked.length > control.maxItems) {
      return { error: `Pick at most ${control.maxItems}` }
    }
    return picked.length > 0 || field.required ? { value: picked } : {}
  }
  const text = typeof draft === "string" ? draft : ""
  if (text.trim() === "") {
    return field.required ? { error: REQUIRED } : {}
  }
  if (control.kind === "choice" && !offers(control.options, text)) {
    return { error: NOT_AN_OPTION }
  }
  if (control.kind === "number") {
    const value = Number(text)
    if (!Number.isFinite(value)) {
      return { error: NOT_A_NUMBER }
    }
    if (control.integer && !Number.isInteger(value)) {
      return { error: NOT_WHOLE }
    }
    if (control.minimum !== null && value < control.minimum) {
      return { error: `At least ${control.minimum}` }
    }
    if (control.maximum !== null && value > control.maximum) {
      return { error: `At most ${control.maximum}` }
    }
    return { value }
  }
  if (control.kind === "text") {
    if (control.minLength !== null && text.length < control.minLength) {
      return { error: `At least ${control.minLength} characters` }
    }
    if (control.maxLength !== null && text.length > control.maxLength) {
      return { error: `At most ${control.maxLength} characters` }
    }
  }
  return { value: text }
}

/** The answer to send, typed as the schema says, or what to fix first. A
 * `pattern` is left to whoever asked, which checks the answer anyway: the
 * page runs no regular expression a server sent, as one can take longer
 * than any input it would be worth checking. */
export function submission(fields: Field[], drafts: Drafts): Submission {
  const content = byField<ElicitationContentValue>()
  const errors = byField<string>()
  for (const field of fields) {
    const { value, error } = valueOf(field, drafts[field.name] ?? field.initial)
    if (error !== undefined) {
      errors[field.name] = error
    } else if (value !== undefined) {
      content[field.name] = value
    }
  }
  return Object.keys(errors).length > 0 ? { errors } : { content }
}
