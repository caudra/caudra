import { Refused } from "@/lib/api"
import type { Entry, McpDraft, McpServer, Transport } from "@/mcp-servers/api"
import { STALE_SERVERS } from "@/mcp-servers/text"
import { needsConsent, urlProblem } from "@/models/form"

const STALE_STATUS = 412
const PLAIN_HTTP_KIND = "plain_http"
const MS_PER_SECOND = 1000
export const DEFAULT_TIMEOUT_MS = 30_000
const MAX_TIMEOUT_SECONDS = 300
const MAX_NAME_BYTES = 64
const SERVER_NAME = /^[A-Za-z0-9-]+$/
const REFERENCE = /^\{(env|file):[^}]+\}$/

export const NAME_EMPTY = "Enter a name."
export const NAME_INVALID = `Use letters, digits, and dashes, at most ${MAX_NAME_BYTES}.`
export const NAME_TAKEN = "Another server here has this name."
export const COMMAND_EMPTY = "Enter the program to run."
export const ENTRY_NAME_EMPTY = "Enter a name for each value."
export const ENTRY_NAME_TWICE = "Give each name once."
export const ENTRY_VALUE_EMPTY = "Enter a value for each new name."
export const VALUE_FOR_NEW_DESTINATION = "Enter every saved value again. A saved value only goes to the command or address it was saved for."
export const TIMEOUT_INVALID = `Enter a whole number of seconds from 1 to ${MAX_TIMEOUT_SECONDS}, or leave it empty.`
export const CLIENT_ID_EMPTY = "Enter the client ID the authorization server gave you."
export const CONSENT_NEEDED = "Check this box to use an http:// address on another machine."

/** One environment variable or header as the form edits it. A `saved` one keeps its name, and a blank value keeps
 * what the node saved. */
export interface EntryField {
  name: string
  value: string
  saved: boolean
  reference?: string
}

/** The form's fields, as the user types them. */
export interface ServerFields {
  name: string
  transport: Transport
  program: string
  /** One argument per line. */
  args: string
  environment: EntryField[]
  url: string
  headers: EntryField[]
  /** Seconds, or blank for the default. */
  timeout: string
  oauth: boolean
  clientId: string
  clientSecret: string
  allowHttp: boolean
}

export type ServerTarget = { kind: "new" } | { kind: "edit"; server: McpServer }

export const NEW_ENTRY: EntryField = { name: "", value: "", saved: false }
const savedEntries = (entries: readonly Entry[]): EntryField[] => entries.map((entry) => ({ name: entry.name, value: "", saved: true, reference: entry.reference }))

/** Whether a URL as the node shows it hides part of what it saved, a user name, password or query, so a save
 * from here never sends it back. A whole reference is shown as written. */
export function hidesPart(url: string): boolean {
  if (REFERENCE.test(url)) return false
  try {
    const parsed = new URL(url)
    return parsed.username !== "" || parsed.password !== "" || parsed.search !== ""
  } catch {
    return true
  }
}

export function fieldsOf(target: ServerTarget): ServerFields {
  const blank: ServerFields = { name: "", transport: "http", program: "", args: "", environment: [], url: "", headers: [], timeout: "", oauth: false, clientId: "", clientSecret: "", allowHttp: false }
  if (target.kind === "new") return blank
  const { server } = target
  const shown = server.url ?? ""
  return {
    ...blank,
    name: server.name,
    transport: server.transport,
    environment: savedEntries(server.environment),
    url: hidesPart(shown) ? "" : shown,
    headers: savedEntries(server.headers),
    timeout: server.timeout === DEFAULT_TIMEOUT_MS ? "" : String(server.timeout / MS_PER_SECOND),
    oauth: server.oauth !== undefined,
    clientId: server.oauth?.client_id ?? "",
  }
}

const savedOf = (target: ServerTarget) => (target.kind === "edit" ? target.server : null)
const commandOf = (fields: ServerFields) => [fields.program.trim(), ...fields.args.split("\n").map((arg) => arg.trim()).filter(Boolean)]

/** Whether the saved command stays: an edit of a command server with the program left empty. */
export const keepsCommand = (fields: ServerFields, target: ServerTarget) => savedOf(target)?.transport === "stdio" && fields.transport === "stdio" && fields.program.trim() === ""

/** Whether `fields` send the server's saved values somewhere new, where the node never sends them. */
export function movesSecrets(fields: ServerFields, target: ServerTarget): boolean {
  const saved = savedOf(target)
  if (saved === null) return false
  if (saved.transport !== fields.transport) return true
  return fields.transport === "stdio" ? !keepsCommand(fields, target) : fields.url.trim() !== (saved.url ?? "")
}

/** Whether `url` is the address the node saved, a reference included, which the form may send back as it is. */
const keepsUrl = (fields: ServerFields, target: ServerTarget) => {
  const saved = savedOf(target)?.url
  return saved !== undefined && !hidesPart(saved) && fields.url.trim() === saved
}

export const asksConsent = (fields: ServerFields, target: ServerTarget) => fields.transport === "http" && !keepsUrl(fields, target) && needsConsent(fields.url)

export type FieldProblems = Partial<Record<"name" | "program" | "url" | "allowHttp" | "environment" | "headers" | "timeout" | "clientId", string>>

function entriesProblem(entries: readonly EntryField[], moved: boolean): string | undefined {
  const names = entries.map((entry) => entry.name.trim())
  if (names.some((name) => name === "")) return ENTRY_NAME_EMPTY
  if (new Set(names).size !== names.length) return ENTRY_NAME_TWICE
  if (entries.some((entry) => !entry.saved && entry.value === "")) return ENTRY_VALUE_EMPTY
  if (moved && entries.some((entry) => entry.saved && entry.value === "" && entry.reference === undefined)) return VALUE_FOR_NEW_DESTINATION
  return undefined
}

function timeoutProblem(text: string): string | undefined {
  if (text.trim() === "") return undefined
  const seconds = Number(text)
  return Number.isInteger(seconds) && seconds >= 1 && seconds <= MAX_TIMEOUT_SECONDS ? undefined : TIMEOUT_INVALID
}

/** What keeps `fields` from saving, by field. The node checks them again. */
export function problemsOf(fields: ServerFields, target: ServerTarget, taken: readonly string[]): FieldProblems {
  const problems: FieldProblems = {}
  const name = fields.name.trim()
  if (target.kind === "new") {
    if (name === "") problems.name = NAME_EMPTY
    else if (name.length > MAX_NAME_BYTES || !SERVER_NAME.test(name)) problems.name = NAME_INVALID
    else if (taken.includes(name)) problems.name = NAME_TAKEN
  }
  const moved = movesSecrets(fields, target)
  if (fields.transport === "stdio") {
    if (fields.program.trim() === "" && !keepsCommand(fields, target)) problems.program = COMMAND_EMPTY
    const environment = entriesProblem(fields.environment, moved)
    if (environment) problems.environment = environment
  } else {
    const url = keepsUrl(fields, target) ? null : urlProblem(fields.url)
    if (url !== null) problems.url = url
    else if (asksConsent(fields, target) && !fields.allowHttp) problems.allowHttp = CONSENT_NEEDED
    const headers = entriesProblem(fields.headers, moved)
    if (headers) problems.headers = headers
    if (fields.oauth && fields.clientId.trim() === "") problems.clientId = CLIENT_ID_EMPTY
  }
  const timeout = timeoutProblem(fields.timeout)
  if (timeout) problems.timeout = timeout
  return problems
}

const valuesOf = (entries: readonly EntryField[]): Record<string, string | null> =>
  Object.fromEntries(entries.map((entry) => [entry.name.trim(), entry.saved && entry.value === "" ? null : entry.value]))

function timeoutOf(fields: ServerFields, target: ServerTarget): number | undefined {
  if (fields.timeout.trim() !== "") return Number(fields.timeout) * MS_PER_SECOND
  const saved = savedOf(target)
  return saved !== null && saved.timeout !== DEFAULT_TIMEOUT_MS ? DEFAULT_TIMEOUT_MS : undefined
}

/** The draft a save sends. A command left empty on an edit goes as `null`, which keeps the saved one, and the
 * summary the node shows is never sent back. */
export function draftOf(fields: ServerFields, target: ServerTarget): McpDraft {
  const timeout = timeoutOf(fields, target)
  const timed = timeout === undefined ? {} : { timeout }
  if (fields.transport === "stdio") {
    return { ...timed, command: keepsCommand(fields, target) ? null : commandOf(fields), environment: valuesOf(fields.environment) }
  }
  const savedOauth = savedOf(target)?.oauth
  const secret = fields.clientSecret.trim()
  const oauth = fields.oauth
    ? {
        client_id: fields.clientId.trim(),
        ...(secret !== "" ? { client_secret: secret } : savedOauth?.client_secret !== undefined && { client_secret: null }),
        ...(savedOauth?.callback_port !== undefined && { callback_port: savedOauth.callback_port }),
        ...(savedOauth?.callback_path !== undefined && { callback_path: savedOauth.callback_path }),
        ...(savedOauth?.callback_hostname !== undefined && { callback_hostname: savedOauth.callback_hostname }),
      }
    : undefined
  return {
    ...timed,
    url: fields.url.trim(),
    headers: valuesOf(fields.headers),
    ...(oauth && { oauth }),
    ...(asksConsent(fields, target) && { allow_http: fields.allowHttp }),
  }
}

const kindOf = (error: unknown) => (error instanceof Refused ? (error.details as { kind?: unknown } | undefined)?.kind : undefined)

export const refusedStale = (error: unknown) => error instanceof Refused && error.status === STALE_STATUS
export const refusedPlainHttp = (error: unknown) => kindOf(error) === PLAIN_HTTP_KIND

/** What the page says of a refused request. */
export function refusalOf(error: unknown): string {
  if (refusedStale(error)) return STALE_SERVERS
  return error instanceof Error ? error.message : String(error)
}

/** The server's command as the node shows it, with `…` for an argument it keeps back. */
export const commandSummary = (command: readonly string[] | undefined) => (command ?? []).join(" ")
