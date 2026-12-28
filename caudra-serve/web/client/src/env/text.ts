import type { EnvSource, Forwarding, HubUse, LentKind, LentStatus, PassRow } from "@/env/api"

export const ENV_TITLE = "Variables"
export const NODE_ENV_TITLE = "Variables and secrets"
export const SELF_ENV_DETAIL = "The variables this machine's shell commands get. A value shows only when you reveal it. The secrets of the hub have a page of their own."
export const NODE_ENV_DETAIL = "The variables and secrets this node's shell commands get. Values stay on the node. Secrets never show here, and a variable shows only when you reveal it."
export const HUB_ENV_DETAIL = "This hub's own variables, which reach every space, and the entries it lends to nodes. A node keeps a lent value in memory only."
export const LOADING_ENV = "Loading variables…"
export const LOADING_SECRETS = "Loading secrets…"
export const ENV_UNSUPPORTED = "This node runs a Caudra too old to manage its variables from here."
export const STALE_ENV = "The variables changed since this page read them, so nothing was saved. The page shows them as they are now. Make the change again."
export const STALE_HUB_ENV = "The hub's entries changed since this page read them, so nothing was saved. The page shows them as they are now."
export const READ_ONLY = "This node lets this page read its variables but not change them."

export const LENT_SECTION = "Lent by the hub"
export const LENT_DETAIL = "The hub lends these. A value the node sets itself wins over a lent one."
export const VARIABLES_SECTION = "Variables"
export const VARIABLES_DETAIL = "Set in [agent.shell_env] of this machine's caudra.toml."
export const SECRETS_SECTION = "Secrets"
export const SECRETS_DETAIL = "A saved value never shows again, and shell output hides it."
export const SECRET_SPACE_HINT = "Only its sessions get the secret."
export const PROFILES_DETAIL = "Each one keeps its own sign-ins. Pick one in a browser tab."
export const LOADING_PROFILES = "Loading browser profiles…"
export const PROFILES_FAILED = "The browser profiles could not be loaded."
export const NO_PROFILES = "No browser profiles here."
export const FORWARDED_SECTION = "Forwarded from this machine"
export const FORWARDED_DETAIL = "Variables from this machine's own environment. Only their names show here."

export const NO_LENT = "The hub lends this node no variables."
export const NO_VARIABLES = "No variables set."
export const NO_SECRETS = "No secrets saved."
export const NO_HOST = "No variables match."

export const KIND_LABELS: Record<LentKind, string> = { variable: "Variable", secret: "Secret" }
export const MASKED = "••••••••"
export const REVEAL = "Reveal"
export const HIDE = "Hide"
export const EDIT = "Edit"
export const DELETE = "Delete"
export const CANCEL = "Cancel"
export const SAVE = "Save"
export const SAVING = "Saving…"
export const ADD_VARIABLE = "Add variable"
export const EDIT_VARIABLE = "Edit variable"
export const ADD_SECRET = "Add secret"
export const REPLACE = "Replace"
export const REPLACE_SECRET = "Replace secret"
export const RENEW = "Renew 24 h"
export const MOVE = "Move to all sessions"
export const ADD_PATTERN = "Add pattern"
export const REMOVE_PATTERN = (pattern: string) => `Remove ${pattern}`
export const NAME = "Name"
export const VALUE = "Value"
export const LABEL = "Label"
export const KIND = "Kind"
export const PATTERN = "Pattern"
export const VALUE_HINT = "A literal value, or a reference such as {env:NAME} or {file:~/path}."
export const SECRET_VALUE_HINT = "Saved as written. It never shows again."
export const PATTERN_HINT = "A name, or a prefix ending in * such as AWS_*."
export const FILTER_HOST = "Filter variables"
export const ACTIONS_FOR = (name: string) => `Actions for ${name}`

export const ALL_SESSIONS = "All sessions"
/** `words` about every session, for those of `space` alone where one is named. */
export const inSpace = (words: string, space: string | null) => (space === null ? words : `${words} in ${space}`)
export const EXPIRED = "Expired"
const MINUTE_MS = 60_000
const MINUTES_PER_HOUR = 60
/** How long a session secret has left, such as "Expires in 3 h 12 min", or that it expired. */
export function timeLeft(expiresAtMs: number, now: number): string {
  const minutes = Math.floor((expiresAtMs - now) / MINUTE_MS)
  if (expiresAtMs <= now) return EXPIRED
  if (minutes < 1) return "Expires in under a minute"
  const hours = Math.floor(minutes / MINUTES_PER_HOUR)
  const rest = minutes % MINUTES_PER_HOUR
  return `Expires in ${hours > 0 ? `${hours} h ` : ""}${hours > 0 && rest === 0 ? "" : `${rest} min`}`.trimEnd()
}
export const sessionScope = (title: string | null | undefined, id: string) => title || `Session ${id.slice(-8)}`
export const LEND_ONLY = "Lend only"
/** What the hub's own choice does to one of its config's names. */
export const hubUseText = (hub: HubUse) =>
  `${hub.state === "replaced" ? `This hub uses ${hub.entry.label} instead.` : "This hub uses no entry of this name."} It can still lend this one to nodes.`

export const deleteVariableTitle = (name: string) => `Delete ${name}?`
export const DELETE_VARIABLE_DETAIL = "Shell commands stop getting it. Commands already running keep what they have."
export const deleteSecretTitle = (name: string, space: string | null) => `${inSpace(`Delete secret ${name}`, space)}?`
export const DELETE_SECRET_DETAIL = "Its value is gone for good. Commands already running keep what they have."
export const FOREIGN_ENTRY = "A variable of this name is already set. Replace it with the secret?"

export const savedVariable = (name: string) => `Saved ${name}.`
export const deletedVariable = (name: string) => `Deleted ${name}.`
export const savedSecret = (name: string) => `Saved secret ${name}.`
export const deletedSecret = (name: string) => `Deleted secret ${name}.`
export const renewedSecret = (name: string) => `Renewed ${name} for 24 hours.`
export const movedSecret = (name: string, space: string | null) => `${inSpace(`${name} now reaches every session`, space)}.`
export const forwardedName = (name: string, on: boolean) => (on ? `Forwarding ${name}.` : `Stopped forwarding ${name}.`)
export const patternAdded = (pattern: string) => `Forwarding ${pattern}.`
export const patternRemoved = (pattern: string) => `Removed ${pattern}.`

export const INVALID_NAME = "Use letters, digits and _, starting with a letter or _."
const BASH_PREFIX = "BASH_"
export const RESERVED_NAME = "This name decides how Bash starts, so no shell command gets it."
const NAME_PATTERN = /^[A-Za-z_][A-Za-z0-9_]*$/
const PATTERN_SYNTAX = /^[A-Za-z_][A-Za-z0-9_]*\*?$/
export const INVALID_PATTERN = "Use a name, or a prefix ending in * such as AWS_*."
export const BARE_STAR = "A bare * would forward every variable, provider keys included."
export const VALUE_REQUIRED = "Enter a value."
export const LABEL_REQUIRED = "Enter a label."

/** Why `name` cannot be a variable, or null when it may be one. The node checks the names it reserves on save. */
export function nameProblem(name: string): string | null {
  if (!NAME_PATTERN.test(name)) return INVALID_NAME
  return name.startsWith(BASH_PREFIX) ? RESERVED_NAME : null
}

export function patternProblem(pattern: string): string | null {
  if (pattern === "*") return BARE_STAR
  return PATTERN_SYNTAX.test(pattern) ? null : INVALID_PATTERN
}

const OWN_SOURCES: Record<string, string> = { forwarded: "its forwarded value", set: "its own variable", secret: "its own secret" }
const VARIABLE_REFUSALS: Record<string, string> = {
  reserved_variable_name: "shell commands get this name from Caudra itself",
  duplicate_variable_name: "the hub lent two entries of this name",
  invalid_name: "the name is not a variable name",
}
/** Why a node refused one of the hub's env entries, from the node's code. */
export const variableRefused = (code: string) => `The node refused it: ${VARIABLE_REFUSALS[code] ?? code}.`
/** What a node holds instead of an entry a save meant to give it. */
export const heldConflict = (label: string | undefined) =>
  `It holds ${label ?? "another entry"} of this name, so nothing changed. Select it again to switch.`

export const STATUS_LABELS: Record<LentStatus["state"], string> = { active: "Active", overridden: "Overridden", unavailable: "Unavailable", refused: "Refused" }
/** What a lent row's badge says, with why for an overridden or refused one. */
export function lentStatusText(status: LentStatus): string {
  if (status.state === "overridden") return `Overridden by ${OWN_SOURCES[status.detail] ?? status.detail}`
  if (status.state === "refused") return variableRefused(status.detail)
  if (status.state === "unavailable") return "The link to the hub is down"
  return STATUS_LABELS.active
}

export const SOURCE_LABELS: Record<EnvSource, string> = { process: "Process", global_env_file: "Global .env", project_env_file: "Project .env" }
export const HOST_GROUPS = { forwarded: "Forwarded", not_forwarded: "Not forwarded", unforwardable: "Not forwardable" } as const
const UNFORWARDABLE: Record<string, string> = {
  invalid_name: "Not a variable name",
  project_env_file: "Only the project's .env sets it",
  bash_startup: "It decides how Bash starts",
}
/** Why a host variable is forwarded as it is, or null when its switch says it all. */
export function forwardingDetail(forwarding: Forwarding): string | null {
  switch (forwarding.state) {
    case "built_in": return "Always forwarded"
    case "host_pane": return "From the terminal pane"
    case "prefix": return `Matches ${forwarding.detail}`
    case "unforwardable": return UNFORWARDABLE[forwarding.detail] ?? forwarding.detail
    default: return null
  }
}
export const forwardLabel = (name: string) => `Forward ${name}`

/** What one `pass` pattern forwards now. */
export function passMatches(row: PassRow): string {
  switch (row.matches.state) {
    case "present": return "Present"
    case "absent": return "Not set here"
    case "names": return row.matches.names === 1 ? "1 name" : `${row.matches.names} names`
    case "invalid": return "Invalid"
  }
}

export const LENDABLE_SECTION = "Lendable entries"
export const FROM_LENDING_LIST = "From the lending list"
export const EMPTY_LENDING_LIST = "The lending list is empty."
export const NO_ENTRY = "None"
export const LENDABLE_DETAIL = "Entries this hub can lend to nodes. Several entries can share a name, and a node holds one entry per name."
export const NO_ENTRIES = "No entries yet. The hub's own variables and secrets show here too."
export const ADD_ENTRY = "Add entry"
export const EDIT_ENTRY = "Edit entry"
export const USE_ON_HUB = "Use on this hub"
export const USED_ON_HUB = "Used on this hub"
export const FROM_CONFIG = "From this hub's config"
export const PASS_UNLENDABLE = "Forwarded from this hub's own environment, so the hub never lends it"
export const entryCount = (count: number) => (count === 1 ? "1 entry" : `${count} entries`)
export const heldBy = (count: number) => (count === 0 ? "Held by no node" : count === 1 ? "Held by 1 node" : `Held by ${count} nodes`)
export const inUseOnHub = (label: string) => `${label} is in use on this hub. Turn this on to use the new entry instead.`
export const deleteEntryTitle = (label: string) => `Delete ${label}?`
export const deleteEntryDetail = (holders: number) =>
  holders === 0 ? "No node holds it." : `${heldBy(holders)}. Each loses it now. Commands already running keep what they have.`
export const createdEntry = (label: string) => `Added ${label}.`
export const changedEntry = (label: string) => `Saved ${label}.`
export const deletedEntry = (label: string) => `Deleted ${label}.`
export const VIEW_ON_HUB = "View on hub"

/** What This hub's row of Manage nodes says of one entry, given the entry the hub uses for its name now. */
export const hubEntryWords = (label: string, current: string | null) => ({
  review: { on: current === null ? `Use ${label} on this hub` : `Use ${label} on this hub instead of ${current}`, off: `Stop using ${label} on this hub` },
  result: { on: USED_ON_HUB, off: "Not used on this hub" },
  replaces: current === null ? undefined : `Replaces ${current} on this hub`,
})
