import { Refused } from "@/lib/api"
import type { Entry, McpDraft, McpServer, Transport } from "@/mcp-servers/api"
import { STALE_SERVERS } from "@/mcp-servers/text"
import { needsConsent, urlProblem } from "@/models/form"

const STALE_STATUS = 412
const PLAIN_HTTP_KIND = "plain_http"
const KEPT_SIGN_IN_KINDS = ["partly_removed", "retry"]
const UNKNOWN_SERVER_KIND = "unknown_server"
const REDIRECT_KIND = "redirect"
const MS_PER_SECOND = 1000
export const DEFAULT_TIMEOUT_MS = 30_000
const MAX_TIMEOUT_MS = 300_000
const MAX_NAME_BYTES = 64
const SERVER_NAME = /^[A-Za-z0-9-]+$/
const REFERENCE = /^\{(env|file):[^}]+\}$/
/** Seconds to the millisecond, the finest timeout the node keeps. */
const SECONDS = /^\d+(\.\d{1,3})?$/

export const NAME_EMPTY = "Enter a name."
export const NAME_INVALID = `Use letters, digits, and dashes, at most ${MAX_NAME_BYTES}.`
export const NAME_TAKEN = "Another server here has this name."
export const COMMAND_EMPTY = "Enter the program to run."
export const ENTRY_NAME_EMPTY = "Enter a name for each value."
export const ENTRY_NAME_TWICE = "Give each name once."
export const ENTRY_VALUE_EMPTY = "Enter a value for each new name."
export const VALUE_FOR_NEW_DESTINATION = "Enter each saved value again, or remove it. A saved value only goes to the command or address it was saved for."
export const TIMEOUT_INVALID = `Enter a number of seconds from 0.001 to ${MAX_TIMEOUT_MS / MS_PER_SECOND}, or leave it empty.`
export const CLIENT_ID_EMPTY = "Enter the client ID the authorization server gave you."
export const SECRET_FOR_NEW_DESTINATION = "Enter the client secret again, or remove it. A saved secret only goes to the address it was saved for."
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
  /** The saved client secret goes, rather than staying while the field is blank. */
  removeClientSecret: boolean
  /** Consent to plain HTTP for the address in `url`, sent only while the form asks for it. */
  allowHttp: boolean
  /** The address the node refused for plain HTTP, such as a saved reference the page cannot read, so the form asks
   * for consent while `url` stays that address. */
  consentAskedFor: string | null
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
  const blank: ServerFields = {
    name: "", transport: "http", program: "", args: "", environment: [], url: "", headers: [], timeout: "", oauth: false, clientId: "", clientSecret: "", removeClientSecret: false,
    allowHttp: false, consentAskedFor: null,
  }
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

/** Whether `url` still reads as the address the node showed, a reference included, so a save keeps the saved one as
 * written. */
const keepsUrl = (fields: ServerFields, target: ServerTarget) => {
  const saved = savedOf(target)?.url
  return saved !== undefined && !hidesPart(saved) && fields.url.trim() === saved
}

/** Whether the form asks for consent to plain HTTP: the address goes past this machine over http, or the node
 * refused this address for it. Kept or new, the consent goes with each save. */
export const asksConsent = (fields: ServerFields) =>
  fields.transport === "http" && (needsConsent(fields.url) || (fields.consentAskedFor !== null && fields.consentAskedFor === fields.url.trim()))

/** The fields after the address changes to `url`: consent given for the old address does not carry over. */
export const withUrl = (fields: ServerFields, url: string): ServerFields => ({ ...fields, url, allowHttp: url.trim() === fields.url.trim() && fields.allowHttp })

export type FieldProblems = Partial<Record<"name" | "program" | "url" | "allowHttp" | "environment" | "headers" | "timeout" | "clientId" | "clientSecret", string>>

/** A saved value only goes where it was saved for, a reference included, so at a new destination each one is entered
 * again or removed. */
function entriesProblem(entries: readonly EntryField[], moved: boolean): string | undefined {
  const names = entries.map((entry) => entry.name.trim())
  if (names.some((name) => name === "")) return ENTRY_NAME_EMPTY
  if (new Set(names).size !== names.length) return ENTRY_NAME_TWICE
  if (entries.some((entry) => !entry.saved && entry.value === "")) return ENTRY_VALUE_EMPTY
  if (moved && entries.some((entry) => entry.saved && entry.value === "")) return VALUE_FOR_NEW_DESTINATION
  return undefined
}

/** The timeout the field asks for in milliseconds, or null when it names none the node takes. */
function timeoutMs(text: string): number | null {
  const given = text.trim()
  if (!SECONDS.test(given)) return null
  const ms = Math.round(Number(given) * MS_PER_SECOND)
  return ms >= 1 && ms <= MAX_TIMEOUT_MS ? ms : null
}

/** Whether the timeout reads as the form opened with it, so a save leaves the saved one as it is. */
const keepsTimeout = (fields: ServerFields, target: ServerTarget) => target.kind === "edit" && fields.timeout.trim() === fieldsOf(target).timeout

function timeoutProblem(fields: ServerFields, target: ServerTarget): string | undefined {
  if (fields.timeout.trim() === "" || keepsTimeout(fields, target)) return undefined
  return timeoutMs(fields.timeout) === null ? TIMEOUT_INVALID : undefined
}

/** Whether a saved client secret is neither entered again nor removed. */
const keepsClientSecret = (fields: ServerFields, target: ServerTarget) =>
  savedOf(target)?.oauth?.client_secret !== undefined && fields.clientSecret.trim() === "" && !fields.removeClientSecret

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
    else if (asksConsent(fields) && !fields.allowHttp) problems.allowHttp = CONSENT_NEEDED
    const headers = entriesProblem(fields.headers, moved)
    if (headers) problems.headers = headers
    if (fields.oauth && fields.clientId.trim() === "") problems.clientId = CLIENT_ID_EMPTY
    if (fields.oauth && moved && keepsClientSecret(fields, target)) problems.clientSecret = SECRET_FOR_NEW_DESTINATION
  }
  const timeout = timeoutProblem(fields, target)
  if (timeout) problems.timeout = timeout
  return problems
}

const valuesOf = (entries: readonly EntryField[]): Record<string, string | null> =>
  Object.fromEntries(entries.map((entry) => [entry.name.trim(), entry.saved && entry.value === "" ? null : entry.value]))

/** The timeout a save sends: none while it reads as it opened, which keeps the saved one, and the default when
 * cleared from another. */
function timeoutOf(fields: ServerFields, target: ServerTarget): number | undefined {
  if (keepsTimeout(fields, target)) return undefined
  if (fields.timeout.trim() !== "") return timeoutMs(fields.timeout) ?? undefined
  const saved = savedOf(target)
  return saved !== null && saved.timeout !== DEFAULT_TIMEOUT_MS ? DEFAULT_TIMEOUT_MS : undefined
}

/** The draft a save sends. A command left empty on an edit goes as `null`, which keeps the saved one, and the
 * summary the node shows is never sent back. An address left as shown goes as `null` too, since the node shows it
 * normalized. A saved client secret goes as `null` to keep it, and is left out once
 * removed. */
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
        ...(secret !== "" ? { client_secret: secret } : keepsClientSecret(fields, target) && { client_secret: null }),
        ...(savedOauth?.callback_port !== undefined && { callback_port: savedOauth.callback_port }),
        ...(savedOauth?.callback_path !== undefined && { callback_path: savedOauth.callback_path }),
        ...(savedOauth?.callback_hostname !== undefined && { callback_hostname: savedOauth.callback_hostname }),
      }
    : undefined
  return {
    ...timed,
    url: keepsUrl(fields, target) ? null : fields.url.trim(),
    headers: valuesOf(fields.headers),
    ...(oauth && { oauth }),
    ...(asksConsent(fields) && { allow_http: fields.allowHttp }),
  }
}

const kindOf = (error: unknown) => (error instanceof Refused ? (error.details as { kind?: unknown } | undefined)?.kind : undefined)

export const refusedStale = (error: unknown) => error instanceof Refused && error.status === STALE_STATUS
export const refusedPlainHttp = (error: unknown) => kindOf(error) === PLAIN_HTTP_KIND
/** A removal that took the server out of the file but left its sign-in. */
export const refusedKeptSignIn = (error: unknown) => KEPT_SIGN_IN_KINDS.some((kind) => kind === kindOf(error))
/** Whether a refused finish ended the sign-in it was for, so only a new one can sign in. A pasted address the node
 * could not read leaves it waiting for another paste, as does a request that never got an answer. */
export const endsSignIn = (error: unknown) => error instanceof Refused && kindOf(error) !== REDIRECT_KIND
/** The node holds neither a server nor a sign-in by the name. */
export const refusedUnknown = (error: unknown) => kindOf(error) === UNKNOWN_SERVER_KIND

/** What the page says of a refused request. */
export function refusalOf(error: unknown): string {
  if (refusedStale(error)) return STALE_SERVERS
  return error instanceof Error ? error.message : String(error)
}

/** The server's command as the node shows it, with `…` for an argument it keeps back. */
export const commandSummary = (command: readonly string[] | undefined) => (command ?? []).join(" ")
