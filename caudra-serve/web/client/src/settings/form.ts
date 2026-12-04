import { Refused } from "@/lib/api"
import { PROCESS_KINDS, type NodeInstance } from "@/nodes/api"
import { refusalSchema, type Applies, type Envelope, type Problem, type SettingEdit, type SettingField, type SettingsSchema, type SettingsTable, type SettingValue, type Source, type Stored, type Written } from "@/settings/api"

/** The statuses a node refuses a write with: a stale revision, and a file it cannot write now. */
export const STALE_STATUS = 412
export const CONFLICT_STATUS = 409
const INVALID_STATUS = 422
export const PENDING_KIND = "migration_pending"
const WHOLE_NUMBER = /^-?\d+$/

export const NOT_A_NUMBER = "Enter a whole number."
export const NOT_A_DECIMAL = "Enter a number such as 2.5."
export const NOT_A_CHOICE = "Pick one of the choices."
export const DUPLICATE_ITEM = "The list holds an item twice."
export const EMPTY_SECRET = "Enter the new value, or cancel the replacement."
export const belowMin = (min: number) => `Enter a number no lower than ${min}.`
export const aboveMax = (max: number) => `Enter a number no higher than ${max}.`
export const SECRET_SET = "Set"
export const SECRET_UNSET = "Not set"
export const NO_PROJECT = "No project"
export const STALE = "These settings changed on the node since this page read them, so nothing was saved. Reload them and make the change again."
export const APPLIES_TEXT: Record<Applies, string> = {
  now: "Applies at once",
  new_session: "Applies to new sessions. A running terminal session picks it up after /reload",
  restart: "Applies after a restart",
}
/** What a key's badge says of when a change to it applies. A change that applies at once needs no badge. */
export const APPLIES_LABELS: Record<Exclude<Applies, "now">, string> = { new_session: "New sessions", restart: "Restart" }
export const SOURCE_LABELS: Record<Source, string> = { default: "Default", global: "Global", project: "Project", env: "Environment", cli: "Command line" }
export const SOURCE_DETAIL: Record<Source, string> = {
  default: "No file sets this key, so its default is in force.",
  global: "The global caudra.toml sets this key. This page edits that file.",
  project: "The project's caudra.toml sets this key, which wins over the global file in that project.",
  env: "An environment variable sets this key in the node's server process.",
  cli: "A command-line option sets this key in the node's server process.",
}
export const PROJECT_ONLY_ANNOTATES = "The form edits the global caudra.toml. A key the project sets shows its value, which wins in that project."
export const GLOBAL_ONLY = "Global only"
export const GLOBAL_ONLY_DETAIL = "A project's caudra.toml cannot set this key."
export const lockedBy = (holder: string) => `Locked by ${holder}`
/** The longest a key's choices may spell, together, to show as one row of buttons rather than a menu. */
const SEGMENTED_CHOICE_CHARACTERS = 28
const SEGMENTED_CHOICES = 4
const TOP_LEVEL = "Top level"
const CODE_MARK = "`"
/** The end of a sentence: a full stop, then space and a capital letter or code. */
const SENTENCE_END = /\.\s+(?=[A-Z`])/g
/** The default an empty list states, which the page leaves out. */
const EMPTY_LIST = "[]"
export const ON = "On"
export const OFF = "Off"
export const USES_REFERENCE = "Uses a reference, so it can't be copied."
export const SECRET_NOT_COPIED = "A secret. Caudra never copies secrets."
export const HIDDEN_NOT_COPIED = "Holds a value this page can't show, so it can't be copied."
export const lockedNotCopied = (holder: string) => `${lockedBy(holder)}, so it can't be copied.`
const REFERENCE_MARKS = ["{env:", "{file:"]

export function fieldLabel(field: SettingField): string {
  return field.label ?? field.name
}

export function tableTitle(table: SettingsTable): string {
  return table.title ?? (table.path.join(".") || TOP_LEVEL)
}

/** Whether a choice key's choices fit one row of buttons. */
export function segmented(field: SettingField): boolean {
  return field.choices.length <= SEGMENTED_CHOICES && field.choices.join("").length <= SEGMENTED_CHOICE_CHARACTERS
}

/** The default the page states for `field`, null when it has none worth stating: a secret's, or an empty list. */
export function shownDefault(field: SettingField): string | null {
  const text = field.default_text
  return text === null || text === "" || text === EMPTY_LIST ? null : text
}

/** Whether `field`'s control is small enough to sit beside its name: a switch, a number, or one choice. */
export function compactControl(field: SettingField): boolean {
  if (field.secret) return false
  return field.kind === "bool" || field.kind === "integer" || field.kind === "float" || field.kind === "choice"
}

/** A key's description as its first sentence and the rest, which the page shows on request. The rest is empty when
 * the description is one sentence. A full stop inside code ends no sentence. */
export function summaryOf(text: string): { summary: string; rest: string } {
  for (const end of text.matchAll(SENTENCE_END)) {
    const summary = text.slice(0, end.index + 1)
    if (summary.split(CODE_MARK).length % 2 === 1) return { summary, rest: text.slice(end.index + end[0].length) }
  }
  return { summary: text, rest: "" }
}

/** `text` split at its backticks, which mark code in a key's description as in the configuration reference. Text
 * with a backtick left open stays whole. */
export function codeSpans(text: string): { text: string; code: boolean }[] {
  const parts = text.split(CODE_MARK)
  if (parts.length % 2 === 0) return [{ text, code: false }]
  return parts.map((part, index) => ({ text: part, code: index % 2 === 1 })).filter((span) => span.text !== "")
}

/** What a file holds for a key, as the page may show it. A secret shows only its reference or that it is set. */
export function storedText(stored: Stored): string {
  switch (stored.state) {
    case "value":
      return Array.isArray(stored.value) ? stored.value.join(", ") : typeof stored.value === "boolean" ? (stored.value ? ON : OFF) : String(stored.value)
    case "reference":
      return stored.reference
    case "hidden":
      return SECRET_SET
    case "raw":
      return stored.toml
  }
}

/** Whether `stored` names an `{env:…}` or `{file:…}` reference, whole or inside a string or a list item, which means
 * something else on each node. */
export function namesReference(stored: Stored): boolean {
  if (stored.state === "reference") return true
  if (stored.state !== "value") return false
  const items = Array.isArray(stored.value) ? stored.value : [stored.value]
  return items.some((item) => typeof item === "string" && REFERENCE_MARKS.some((mark) => item.includes(mark)))
}

/** Whether a key other than a secret stores a value naming a reference, which the page never copies. */
export const usesReference = (field: SettingField, envelope: Envelope | undefined) =>
  !field.secret && envelope?.stored !== null && envelope?.stored !== undefined && namesReference(envelope.stored)

/** Whether a key may be copied to other nodes: never a secret or a locked key, and only a plain value that names no
 * reference, or none. */
export const copyable = (field: SettingField, envelope: Envelope | undefined) =>
  !field.secret && envelope !== undefined && envelope.locked_by === null && (envelope.stored === null || envelope.stored.state === "value") && !usesReference(field, envelope)

/** Why the bulk apply dialog cannot copy a key from its source, null when it can. */
export function uncopyableReason(field: SettingField, envelope: Envelope): string | null {
  if (field.secret) return SECRET_NOT_COPIED
  if (envelope.locked_by !== null) return lockedNotCopied(envelope.locked_by)
  if (usesReference(field, envelope)) return USES_REFERENCE
  return copyable(field, envelope) ? null : HIDDEN_NOT_COPIED
}

/** What the form holds for a key the user changed: a value as typed, or the key removed, so the default applies. */
export type Input = boolean | string | string[]
export type Draft = { op: "set"; input: Input } | { op: "unset" }
export type Drafts = Readonly<Record<string, Draft>>

/** Why a save did not happen: the node's file moved on, cannot be written now, or refused some values. */
export type SaveFailure =
  | { kind: "stale"; message: string }
  | { kind: "pending"; message: string }
  | { kind: "invalid"; message: string; problems: Record<string, string> }
  | { kind: "failed"; message: string }

export function fieldsOf(schema: SettingsSchema): SettingField[] {
  return schema.sections.flatMap((section) => section.tables.flatMap((table) => table.fields))
}

/** What the form shows for a key before the user changes it: the value in force, as the key's kind holds it. A
 * secret starts empty, as the page never learns it. */
export function initialInput(field: SettingField, envelope: Envelope | undefined): Input {
  const shown = envelope?.effective?.state === "value" ? envelope.effective.value : field.default
  switch (field.kind) {
    case "bool":
      return shown === true
    case "list":
      return Array.isArray(shown) ? shown : []
    default:
      return field.secret || shown === null || Array.isArray(shown) ? "" : String(shown)
  }
}

/** Whether `draft` leaves `field` as the page read it, so it changes nothing. Replacing a secret always changes it. */
export function changesNothing(field: SettingField, envelope: Envelope | undefined, draft: Draft): boolean {
  if (draft.op !== "set" || field.secret) return false
  const initial = initialInput(field, envelope)
  const typed = draft.input
  if (Array.isArray(initial) && Array.isArray(typed)) return initial.length === typed.length && initial.every((item, index) => item === typed[index])
  return initial === typed
}

/** The value `input` spells for `field`, or why it does not fit. No message repeats the value. */
export function parseInput(field: SettingField, input: Input): { value: SettingValue } | { error: string } {
  switch (field.kind) {
    case "bool":
      return { value: input === true }
    case "integer": {
      const text = String(input).trim()
      if (!WHOLE_NUMBER.test(text)) return { error: NOT_A_NUMBER }
      return bounded(field, Number(text))
    }
    case "float": {
      const text = String(input).trim()
      const number = Number(text)
      if (text === "" || !Number.isFinite(number)) return { error: NOT_A_DECIMAL }
      return bounded(field, number)
    }
    case "choice":
      return field.choices.includes(String(input)) ? { value: String(input) } : { error: NOT_A_CHOICE }
    case "list": {
      const items = (Array.isArray(input) ? input : []).map((item) => item.trim()).filter((item) => item !== "")
      if (new Set(items).size !== items.length) return { error: DUPLICATE_ITEM }
      if (field.choices.length > 0 && items.some((item) => !field.choices.includes(item))) return { error: NOT_A_CHOICE }
      return { value: items }
    }
    case "text":
      if (field.secret && String(input) === "") return { error: EMPTY_SECRET }
      return { value: String(input) }
  }
}

function bounded(field: SettingField, number: number): { value: number } | { error: string } {
  if (field.min !== null && number < field.min) return { error: belowMin(field.min) }
  if (field.max !== null && number > field.max) return { error: aboveMax(field.max) }
  return { value: number }
}

/** The edits `drafts` make, in schema order, and why each draft that does not fit does not. */
export function pendingEdits(schema: SettingsSchema, drafts: Drafts): { edits: SettingEdit[]; problems: Record<string, string> } {
  const edits: SettingEdit[] = []
  const problems: Record<string, string> = {}
  for (const field of fieldsOf(schema)) {
    const draft = drafts[field.key]
    if (draft === undefined) continue
    if (draft.op === "unset") {
      edits.push({ op: "unset", key: field.key })
      continue
    }
    const parsed = parseInput(field, draft.input)
    if ("error" in parsed) problems[field.key] = parsed.error
    else edits.push({ op: "set", key: field.key, value: parsed.value })
  }
  return { edits, problems }
}

/** What a secret key holds, as the page may show it: its reference as written, or only whether it is set. */
export function secretState(envelope: Envelope | undefined): string {
  const stored = envelope?.stored ?? envelope?.effective
  if (stored?.state === "reference") return stored.reference
  return stored === null || stored === undefined ? SECRET_UNSET : SECRET_SET
}

/** Why the value in force is not the one this page edits, null when it is. */
export function overrideNote(field: SettingField, envelope: Envelope | undefined): string | null {
  const variable = field.env ?? "An environment variable"
  switch (envelope?.source) {
    case "env":
      return field.env_overrides
        ? `${variable} overrides this in the node's server process. Saving changes the global caudra.toml, which applies where the variable is not set.`
        : `${variable} sets this in the node's server process while the global caudra.toml leaves it unset. A value saved here replaces it.`
    case "project":
      return "The project sets this, which wins over the global caudra.toml in that project."
    case "cli":
      return "A command-line option overrides this in the node's server process."
    default:
      return null
  }
}

/** Why the node's server process ignores the key's variable, null when it does not. */
export function ignoredNote(field: SettingField, envelope: Envelope | undefined): string | null {
  if (!envelope?.env_invalid) return null
  return `${field.env ?? "The key's environment variable"} is set in the node's server process to something this key does not take, so the process ignores it.`
}

/** The drafts left once a save of `submitted` went through: each one changed while the save was on its way. */
export function unsentDrafts(current: Drafts, submitted: Drafts): Drafts {
  return Object.fromEntries(Object.entries(current).filter(([key, draft]) => submitted[key] !== draft))
}

/** Why the node refused a save, with each refused key's reason. */
export function saveFailure(error: unknown, edits: readonly SettingEdit[]): SaveFailure {
  if (!(error instanceof Refused)) return { kind: "failed", message: error instanceof Error ? error.message : String(error) }
  if (error.status === STALE_STATUS) return { kind: "stale", message: STALE }
  const refusal = refusalSchema.safeParse(error.details)
  if (error.status === CONFLICT_STATUS && refusal.success && refusal.data.kind === PENDING_KIND) return { kind: "pending", message: error.message }
  if (error.status === INVALID_STATUS) return { kind: "invalid", message: error.message, problems: refusedKeys(error, edits.map((edit) => edit.key)) }
  return { kind: "failed", message: error.message }
}

/** Why the node refused each key of a write that sent `keys` in order, empty when it named none. */
export function refusedKeys(error: Refused, keys: readonly string[]): Record<string, string> {
  const refusal = refusalSchema.safeParse(error.details)
  if (error.status !== INVALID_STATUS || !refusal.success) return {}
  return keyed(refusal.data.errors ?? [], keys)
}

function keyed(problems: Problem[], keys: readonly string[]): Record<string, string> {
  return Object.fromEntries(
    problems
      .map((problem) => [problem.key ?? keys[problem.index] ?? "", problem.message] as const)
      .filter(([key]) => key !== ""),
  )
}

/** Which running processes a saved change needs something of: a restart for any key that applies after one,
 * else a new session for any that applies to new sessions. Null when every change applies at once. */
export function savedNotice(written: Written, instances: readonly NodeInstance[]): string | null {
  const restart = written.changed.some((change) => change.applies === "restart")
  const newSession = written.changed.some((change) => change.applies === "new_session")
  if (!restart && !newSession) return null
  const running = instances.map((instance) => `${PROCESS_KINDS[instance.process_kind]} (pid ${instance.pid})`).join(", ")
  if (restart) return running === "" ? "Saved. Restart the node's Caudra processes to apply it." : `Saved. Restart to apply it: ${running}.`
  return running === "" ? "Saved. New sessions pick it up." : `Saved. New sessions pick it up; running terminal sessions after /reload: ${running}.`
}
