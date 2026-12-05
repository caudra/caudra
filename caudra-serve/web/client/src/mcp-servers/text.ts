import type { HubSignIn, Live, Reached, Transport, Trust } from "@/mcp-servers/api"
import type { PillTone } from "@/lib/state-tone"

export const MCP_SERVERS = "MCP servers"
export const MCP_DETAIL = "The MCP servers of this node's global mcp.toml. Values it sends a server, such as variables, headers and client secrets, go to the node and never come back to this page."
export const STDIO_RUNS_HERE = "A command runs on this node as the user Caudra runs as, in every session the node starts on its own files."
export const TRANSPORT_LABELS: Record<Transport, string> = { stdio: "Command", http: "Remote" }
export const OFF = "Off"
export const FROM_HUB = "From hub"
export const URL_HIDDEN_BY_HUB = "Address hidden by the hub"
export const SIGNED_IN = "Signed in"
export const SIGNED_OUT = "Signed out"
export const NOT_RUNNING = "No session runs it now"
export const ADD_SERVER = "Add server"
export const EDIT = "Edit"
export const switchLabel = (name: string) => `${name} on`
export const RECONNECT = "Reconnect"
export const SIGN_IN = "Sign in"
export const SIGN_IN_AGAIN = "Sign in again"
export const SIGN_OUT = "Sign out"
export const REMOVE = "Remove"
export const timeoutText = (ms: number) => `Times out after ${ms / MS_PER_SECOND} s`
const MS_PER_SECOND = 1000

/** What each state a running session holds a server in is called, worst first. */
const LIVE_STATES: { state: string; label: string; tone: PillTone }[] = [
  { state: "refused", label: "Refused", tone: "error" },
  { state: "failed", label: "Failed", tone: "error" },
  { state: "needs_auth", label: "Needs sign-in", tone: "warn" },
  { state: "awaiting_trust", label: "Awaiting approval", tone: "warn" },
  { state: "connecting", label: "Connecting", tone: "busy" },
  { state: "connected", label: "Connected", tone: "ok" },
  { state: "disabled", label: OFF, tone: "muted" },
]

const sessions = (count: number) => (count === 1 ? "1 session" : `${count} sessions`)

/** The worst state any running session holds a server in, as a pill shows it, or null while none runs it. */
export function liveSummary(live: Live): { label: string; tone: PillTone } | null {
  const worst = LIVE_STATES.find(({ state }) => (live[state] ?? 0) > 0)
  return worst === undefined ? null : { label: worst.label, tone: worst.tone }
}

/** Where the running sessions stand with a server, such as "Connected in 2 sessions, failed in 1 session". */
export function liveText(live: Live): string {
  const parts = LIVE_STATES.filter(({ state }) => (live[state] ?? 0) > 0).map(({ state, label }, index) => `${index === 0 ? label : label.toLowerCase()} in ${sessions(live[state] ?? 0)}`)
  return parts.length === 0 ? NOT_RUNNING : parts.join(", ")
}

/** Which running sessions a change reached, in plain words. */
export function reachText({ sessions: count, server_sets: sets }: Reached): string {
  if (count === 0) return "No session runs on the node now, so sessions use it as they start."
  const reached = count === 1 ? "1 running session picked it up." : `${count} running sessions picked it up.`
  if (sets >= count) return reached
  return `${reached} They share ${sets === 1 ? "1 set" : `${sets} sets`} of server connections.`
}

export const savedText = (name: string, reached: Reached) => `Saved ${name}. ${reachText(reached)}`
export const turnedText = (name: string, enabled: boolean, reached: Reached) => `Turned ${name} ${enabled ? "on" : "off"}. ${reachText(reached)}`
export const removedText = (name: string, reached: Reached) => `Removed ${name}. ${reachText(reached)}`
export const reconnectedText = (name: string, reached: Reached) => (reached.sessions === 0 ? `No session runs ${name} now.` : `Reconnecting ${name} in ${sessions(reached.sessions)}.`)
export const signedInText = (name: string, reached: Reached) => `Signed in to ${name}. ${reachText(reached)}`
export const signedOutText = (name: string, reached: Reached) => `Signed out of ${name}. ${reachText(reached)}`
export const signInStayed = (name: string) => `The node removed ${name} from mcp.toml but still holds its sign-in.`
export const RETRY_CLEANUP = "Retry sign-out cleanup"
export const cleanupSkipped = (name: string) => `A server named ${name} is in mcp.toml again, so its sign-in stays.`

export const STALE_SERVERS = "This node's MCP servers changed since this page read them, so nothing was saved. The page now shows them as they are."
export const STALE_FORM = "This node's MCP servers changed after this form opened, so nothing was saved. Reload to see the latest."

export const PROJECT_SERVERS = "Project servers"
export const PROJECT_DETAIL = "Servers of the .caudra/mcp.toml in each project this node lists. Only the node changes them."
export const projectsOmitted = (count: number) => `${count === 1 ? "1 more project is" : `${count} more projects are`} not listed.`
export const TRUST_LABELS: Record<Trust, { label: string; tone: PillTone; detail: string }> = {
  trusted: { label: "Approved", tone: "ok", detail: "The node approved this server, so its sessions start it." },
  untrusted: { label: "Not approved", tone: "warn", detail: "Sessions ask before they start it. Approve it in /mcp on the node." },
  not_required: { label: "No approval needed", tone: "muted", detail: "It reaches a public address, which needs no approval." },
  unknown: { label: "Approval depends on address", tone: "muted", detail: "Whether a session asks first depends on where its host name resolves when the session starts." },
}
export const PROJECT_PROBLEMS = {
  unreadable: "Its mcp.toml does not load. Fix it on the node.",
  outside_roots: "It is outside the directories this node lets the hub reach.",
} as const
export const replacedByHub = (name: string) => `The hub lends a server named ${name}, which runs in its place.`

export const LENT_SERVERS = "From the hub"
export const LENT_DETAIL = "The hub that manages this node lends these servers. The node keeps them in memory only, while its link to the hub is up, and only the hub changes them."
export const MANAGE_ON_HUB = "Choose which servers the node gets on the server's MCP page."
export const LEND_ON_HUB = "Lend them to the nodes this server manages on its MCP page."
export const READ_ONLY_MCP = "This node runs an older Caudra, which shows its MCP servers here but takes no changes from this page. Update it to add servers, turn them on or off, and sign in to them here."
/** Why a node refused one of the hub's MCP servers. */
const LENT_REFUSALS: Record<string, string> = {
  name_taken: "the node has a server of its own by this name. Rename one of them to lend it",
  invalid_server_name: "its name is not a valid server name",
  invalid_base_url: "its address is not one the node accepts",
  invalid_definition: "its timeout or header names are not ones the node takes",
  unsupported_version: "the node runs a Caudra that reads another shape of server",
  too_many_providers: "the node takes at most 8 servers from the hub",
}
const refusal = (code: string) => LENT_REFUSALS[code] ?? code
export const lentRefused = (name: string, code: string) => `The node refused ${name}: ${refusal(code)}.`
/** Why a node refused a server, for a row about that node. */
export const nodeRefusedMcp = (code: string) => `The node refused it: ${refusal(code)}.`

/** Why the hub keeps a server to itself, from the code it gives. */
const UNLENDABLE: Record<string, string> = {
  stdio: "It runs as a command on this server, and a command never leaves it. Only remote servers are lent.",
  url_unresolved: "Its address reads a variable or a file that this server cannot read now, such as a variable that is not set. Set it, or write the address out in mcp.toml, to lend it.",
  headers_and_oauth: "It sends headers and signs in with OAuth too. A server is lent with one or the other.",
  header_values: "A header value has a line break or a character HTTP cannot send, or the headers are too long to lend. Fix them in mcp.toml to lend it.",
  invalid_definition: "Its timeout or header names are not ones a node takes. A lent server cannot set a header such as Host or Content-Length, or one the MCP transport sets itself.",
}
export const UNLENDABLE_FALLBACK = "Its name or address is not one a node takes: the address must be http or https with no user name, password, query, or fragment."
export const unlendableText = (code: string | undefined, reason: string | undefined) => (code !== undefined && UNLENDABLE[code]) || reason || UNLENDABLE_FALLBACK

export const HUB_MCP_DETAIL = "The MCP servers of this server's global mcp.toml. Its own sessions use the ones on for this hub. It can lend the remote ones to the nodes it manages, on for this hub or not, and those nodes hold them in memory only and sign in with what this server lends. Values it sends a server never come back to this page."
export const NO_HUB_MCP = "This server has no MCP servers yet. Add a remote one by its URL to lend it to nodes, or a command that only this server runs."
export const HUB_REMOVE_DETAIL = "This server deletes it from its global mcp.toml and signs it out. Its running sessions stop it, and the nodes it is lent to lose it."
export const ON_THIS_HUB = "On this hub"
export const onThisHubLabel = (name: string) => `${name} on this hub`
export const NODES_ONLY = "Nodes only"
export const THIS_HUB_ITSELF = "this hub"
/** What Manage nodes says of turning a server on or off for this hub's own sessions. */
export const HUB_MCP_WORDS = {
  review: { on: "Turn on for this hub", off: "Turn off for this hub" },
  result: { on: "Turned on", off: "Turned off" },
} as const
export const AUTH_LABELS = { none: "No sign-in", headers: "Headers", oauth: "OAuth" } as const
export const HUB_SIGN_IN: Record<HubSignIn, { label: string; tone: PillTone }> = {
  signed_in: { label: SIGNED_IN, tone: "ok" },
  signed_out: { label: SIGNED_OUT, tone: "warn" },
  refused: { label: "Sign-in refused", tone: "error" },
}
export const SIGNED_OUT_DETAIL = "This server is not signed in, so it lends the server to no node until you sign in."
export const REFUSED_DETAIL = "The server refused to renew this server's sign-in, so no node can use it. Sign in again."
export const signInOnMachine = (name: string) => `Its address reads an {env:} or {file:} reference, which a sign-in from this page would show. Run caudra mcp auth ${name} on the machine that holds its mcp.toml.`
export const SHARED_IDENTITY = "Every node it is lent to signs in as this server, with its one sign-in, so the remote server sees them as one user."
/** The headers whose `{env:}` or `{file:}` reads nothing on the hub now, so no node gets their values. */
export const unresolvedHeaders = (names: readonly string[]) => `No node gets ${names.join(", ")} until this server can read it: a variable it reads is not set, or a file it reads cannot be read.`
export const sendsHeaders = (names: readonly string[]) => `Sends ${names.join(", ")}`
export const setsVariables = (names: readonly string[]) => `Sets ${names.join(", ")}`
export const assignedTo = (nodes: readonly string[]) => (nodes.length === 0 ? "Assigned to no node" : `Assigned to ${nodes.join(", ")}`)
