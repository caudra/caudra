import { z } from "zod"

import { computersPath, type Computer } from "@/computers/api"
import { Refused, signedIn } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import type { PillTone } from "@/lib/state-tone"
import type { Fetch, TokenStorage } from "@/store/shell"

const POST = "POST"
const JSON_HEADERS = { "Content-Type": "application/json" }
const FIREWALLS_ROUTE = "_firewalls"
/** What an older node answers for the firewall route, which it reads as a computer's name. */
const NO_FIREWALL_ROUTE = new Set([404, 405])
const BAD_REQUEST = 400
const REASON_INVALID_NAME = "invalid_name"
const MIN_PORT = 1
const MAX_PORT = 65_535
const RANGE = /^(\d{1,5})\s*[-–]\s*(\d{1,5})$/
const SINGLE = /^\d{1,5}$/
const SCHEME = /^[a-z][a-z0-9+.-]*:\/\//i
const WILDCARD = "*."
const BRACKETS = /^\[|\]$/g
const PUBLIC = "@public"

/** The firewall protocol this page speaks: `FIREWALL_PROTOCOL` in `caudra-computer/src/registry/network.rs`. */
export const FIREWALL_PROTOCOL = 1
/** The policy format: `VERSION` in `caudra-computer/src/firewall.rs`. */
const POLICY_VERSION = 1
/** How many rules a policy holds at most: `MAX_RULES` in `caudra-computer/src/firewall.rs`. */
export const MAX_RULES = 128
/** How long a profile's name may be: `MAX_NAME` in `caudra-computer/src/registry/network.rs`. */
export const MAX_PROFILE_NAME = 80

export const FIREWALL_MODES = ["offline", "restricted", "internet"] as const
const FIREWALL_PROTOCOLS = ["tcp", "udp"] as const
const FIREWALL_STATUSES = ["live", "next_start", "unknown", "busy", "disabled", "legacy"] as const
const REASONS = ["offline", "protected_address", "managed_dns", "denied_host", "internet", "rule", "no_matching_rule"] as const

const ruleSchema = z.object({
  destination: z.string(),
  protocol: z.enum(FIREWALL_PROTOCOLS),
  port: z.number(),
  end_port: z.number().optional(),
  subdomains: z.boolean().default(false),
})
/** A computer's network access: `Policy` in `caudra-computer/src/firewall.rs`. Nothing reaches `denied_hosts` or the names
 * below them, whatever the rules allow. */
export const firewallPolicySchema = z.object({ version: z.number(), mode: z.enum(FIREWALL_MODES), rules: z.array(ruleSchema).default([]), denied_hosts: z.array(z.string()).optional() })
/** How one computer's firewall stands: `network_view` in `caudra-computer/src/registry/network.rs`. A computer a shared
 * change failed on names only its ID, name, status and error. */
const viewSchema = z.object({
  id: z.string(),
  name: z.string(),
  boot: z.number().nullish(),
  revision: z.number().nullish(),
  profile: z.number().nullish(),
  policy: firewallPolicySchema.nullish(),
  status: z.enum(FIREWALL_STATUSES).catch("unknown"),
  error: z.string().nullish(),
}).transform(({ boot, revision, profile, policy, error, ...view }) => ({
  ...view,
  boot: boot ?? null,
  revision: revision ?? null,
  profile: profile ?? null,
  policy: policy ?? null,
  error: error ?? null,
}))
/** Where a node's profile comes from: `ProfileSource` in `caudra-storage/src/computers/firewall.rs`. A hub's copy
 * changes only on the hub, and one the hub no longer assigns keeps its rules until it is kept as the node's own. An older
 * node names none, as its profiles are all its own. */
const profileSourceSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("local") }),
  z.object({ kind: z.literal("hub"), hub: z.string(), tenure: z.string(), profile: z.string() }),
  z.object({ kind: z.literal("detached"), hub: z.string(), profile: z.string() }),
])
const profileSchema = z.object({ id: z.number(), name: z.string(), revision: z.number(), policy: firewallPolicySchema, source: profileSourceSchema.optional() })
export const presetRefSchema = z.object({ id: z.string().min(1), version: z.number().int().positive() })
export const presetSchema = presetRefSchema.extend({ name: z.string(), policy: firewallPolicySchema.extend({ version: z.literal(POLICY_VERSION) }) })
const catalogSchema = z.object({ protocol: z.literal(FIREWALL_PROTOCOL), computers: z.array(viewSchema), profiles: z.array(profileSchema), presets: z.array(presetSchema).optional() })
const reviewSchema = z.object({
  policy: firewallPolicySchema,
  warnings: z.array(z.object({ rule: z.number(), covered_by: z.number(), kind: z.enum(["duplicate", "shadowed"]) })),
})
const decisionSchema = z.object({ allowed: z.boolean(), reason: z.enum(REASONS), rule: z.number().nullable() })
const changedSchema = z.object({ computers: z.array(viewSchema) })

export type FirewallMode = (typeof FIREWALL_MODES)[number]
export type FirewallProtocol = (typeof FIREWALL_PROTOCOLS)[number]
export type FirewallStatus = (typeof FIREWALL_STATUSES)[number]
export type FirewallRule = z.infer<typeof ruleSchema>
export type FirewallPolicy = z.infer<typeof firewallPolicySchema>
export type FirewallView = z.infer<typeof viewSchema>
export type FirewallProfile = z.infer<typeof profileSchema>
export type ProfileSource = z.infer<typeof profileSourceSchema>
export type PresetRef = z.infer<typeof presetRefSchema>
export type FirewallPreset = z.infer<typeof presetSchema>
export type FirewallReview = z.infer<typeof reviewSchema>
export type FirewallDecision = z.infer<typeof decisionSchema>

/** What a node says of firewalls: its Caudra predates them, or its computers' firewalls and its saved profiles. */
export type FirewallCatalog = { state: "outdated" } | { state: "ready"; computers: FirewallView[]; profiles: FirewallProfile[]; presets?: FirewallPreset[] }

/** The computer, boot and firewall revision a change was reviewed against, which the node refuses once any moved. */
export interface FirewallTarget {
  id: string
  boot: number
  revision: number
}

/** A change to firewalls on a node: one computer's own rules, blocking it, following a profile, or a profile with every
 * computer that follows it. */
export type FirewallChange =
  | { action: "apply"; target: FirewallTarget; policy: FirewallPolicy }
  | { action: "block"; target: FirewallTarget }
  | { action: "attach"; target: FirewallTarget; profile: number; revision: number }
  | { action: "update_profile"; profile: number; revision: number; targets: FirewallTarget[]; policy: FirewallPolicy }

export interface FirewallApi {
  /** The node's firewalls, `outdated` when its Caudra answers none in this page's protocol. */
  list: () => Promise<FirewallCatalog>
  /** `policy` as the node saves it, and which rules others already cover. */
  review: (policy: FirewallPolicy) => Promise<FirewallReview>
  /** Whether `policy` lets a computer reach `destination`, worked out by the node without connecting. */
  check: (policy: FirewallPolicy, destination: string, protocol: FirewallProtocol, port: number) => Promise<FirewallDecision>
  /** How each computer the change reached stands afterwards. */
  change: (change: FirewallChange) => Promise<FirewallView[]>
  createProfile: (name: string, policy: FirewallPolicy) => Promise<FirewallProfile>
  removeProfile: (profile: number, revision: number) => Promise<void>
  /** Makes a profile its hub no longer assigns the node's own, which it can then edit. */
  keepProfile: (profile: number, revision: number) => Promise<FirewallProfile>
}

const LOCAL_SOURCE: ProfileSource = { kind: "local" }

/** Where `profile` comes from, its node's own when the node names nothing. */
export function sourceOf(profile: Pick<FirewallProfile, "source">): ProfileSource {
  return profile.source ?? LOCAL_SOURCE
}

export function firewallsPath(node: NodeId): string {
  return `${computersPath(node)}/${FIREWALLS_ROUTE}`
}

/** Whether `error` is how a node too old for firewalls answers their route. */
function outdatedRoute(error: unknown): boolean {
  if (!(error instanceof Refused)) return false
  if (NO_FIREWALL_ROUTE.has(error.status)) return true
  const details = z.object({ reason: z.string() }).safeParse(error.details)
  return error.status === BAD_REQUEST && details.success && details.data.reason === REASON_INVALID_NAME
}

/** `node`'s firewall route, as the signed-in browser. */
export function firewallApi(fetch: Fetch, storage: TokenStorage, node: NodeId): FirewallApi {
  const signed = signedIn(fetch, storage)
  const path = firewallsPath(node)
  const send = async (body: object) =>
    (await signed(path, { method: POST, headers: JSON_HEADERS, body: JSON.stringify({ protocol: FIREWALL_PROTOCOL, ...body }) })).json()
  return {
    list: async () => {
      let body: unknown
      try {
        body = await (await signed(path)).json()
      } catch (error) {
        if (outdatedRoute(error)) return { state: "outdated" }
        throw error
      }
      const parsed = catalogSchema.safeParse(body)
      if (!parsed.success) return { state: "outdated" }
      const { computers, profiles, presets } = parsed.data
      return { state: "ready", computers, profiles, ...(presets && { presets }) }
    },
    review: async (policy) => reviewSchema.parse(await send({ action: "review", policy })),
    check: async (policy, destination, protocol, port) => decisionSchema.parse(await send({ action: "check", policy, destination, protocol_name: protocol, port })),
    change: async (change) => changedSchema.parse(await send(change)).computers,
    createProfile: async (name, policy) => profileSchema.parse(await send({ action: "create_profile", name, policy })),
    removeProfile: async (profile, revision) => {
      await send({ action: "remove_profile", profile, revision })
    },
    keepProfile: async (profile, revision) => profileSchema.parse(await send({ action: "keep_profile", profile, revision })),
  }
}

const FIREWALL = "Firewall"
export const FIREWALLS = "Firewalls"
export const ACCESS = "Access"
export const MODE_LABEL: Record<FirewallMode, string> = { offline: "Offline", restricted: "Restricted", internet: "Internet" }
export const MODE_DETAIL: Record<FirewallMode, string> = {
  offline: "No connections in or out. Its desktop and terminals keep working.",
  restricted: "Only the destinations you list. Everything else is blocked.",
  internet: "Any public address. Private networks and this machine stay blocked.",
}
export const ALLOWED_DESTINATIONS = "Allowed destinations"
export const NO_DESTINATIONS = "No destinations yet, so nothing is allowed."
export const BLOCKED_WEBSITES = "Blocked websites"
export const BLOCKED_WEBSITES_DETAIL = "The firewall blocks these websites in every mode. If you choose a firewall profile, they are dropped unless it blocks them too. To change them, set a JSON policy on the command line, for example with `caudra computer firewall apply`."
export const DESTINATION = "Destination"
export const DESTINATION_PLACEHOLDER = "pypi.org or 203.0.113.0/24"
export const SERVICE = "Service"
const OTHER_PORT = "Other port…"
export const ADVANCED = "Advanced"
export const SUBDOMAINS = "Include its subdomains"
export const PROTOCOL = "Protocol"
export const PORTS = "Ports"
export const PORTS_HINT = "One port or a range, such as 8000-8100."
export const ADD = "Add"
export const ADDING = "Checking…"
export const ENTER_DESTINATION = "Enter a hostname or a public IP address."
export const PORTS_PROBLEM = "Use ports 1 to 65535. The last port must not precede the first."
export const TOO_MANY_RULES = `Use at most ${MAX_RULES} destinations.`
export const CHECK_TITLE = "Check a destination"
export const CHECK_LABEL = "Hostname or IP address"
export const CHECK_PORT = "Port"
export const CHECK_PORT_PROBLEM = "Enter one port between 1 and 65535."
export const CHECK_HINT = "Worked out from these rules on the computer's machine. Nothing connects to it."
export const CHECK = "Check"
export const CHECKING = "Checking…"
export const ALLOWED = "Allowed"
export const BLOCKED = "Blocked"
export const NAME_RESOLVES_LATER = "A name that resolves to a private address is still blocked when the computer connects."
export const LIMITS_TITLE = "What these rules can't do"
export const DESTINATION_LIMIT = "Rules restrict destinations and ports, not HTTP methods or uploads."
export const LIMITS = [
  "A hostname rule allows the addresses that name resolves to. Other sites on those addresses become reachable too.",
  "Rules match names and addresses, never URLs or paths. Caudra doesn't decrypt traffic.",
  DESTINATION_LIMIT,
  "Private networks, cloud metadata and this machine's own addresses stay blocked in every mode.",
  "The computer looks up names through Caudra, so rules can't open DNS ports.",
] as const
export const BLOCK_NOW = "Block internet now"
export const BLOCKING = "Blocking…"
export const APPLY = "Apply"
export const APPLYING = "Applying…"
export const DONE = "Done"
export const CANCEL = "Cancel"
export const TRY_AGAIN = "Try again"
export const REVIEW = "Review"
export const NO_CHANGES = "No changes yet."
export const CHANGES = "Changes"
export const RULES_FROM = "Rules"
export const OWN_RULES = "Only for this computer"
export const NEW_PROFILE = "New profile"
export const PROFILE_NAME = "Name"
export const CREATE_PROFILE = "Create profile"
export const CREATING_PROFILE = "Creating…"
export const PROFILE_NAME_PROBLEM = `Enter a name of 1 to ${MAX_PROFILE_NAME} characters.`
export const REMOVE_PROFILE = "Delete profile…"
export const REMOVE = "Delete"
export const REMOVE_PROFILE_DETAIL = "Computers no longer use it. This can't be undone."
export const PROFILES = "Profiles"
export const PROFILES_DETAIL = "Saved rules that several computers can share. Changing one shows every computer it changes before anything applies."
export const NO_PROFILES = "No profiles yet. Save rules once to give several computers the same access."
export const BUILT_IN_PRESETS = "Built-in presets"
export const PRESETS_DETAIL = `Duplicate a preset to customize it as a shared profile. ${DESTINATION_LIMIT}`
export const DUPLICATE_PRESET = "Duplicate as profile"
export const COMPUTERS = "Computers"
export const NO_FIREWALL_COMPUTERS = "No computers on this machine."
export const AFFECTED = "Computers this changes"
export const NOT_USED = "No computer uses it."
export const LOADING_FIREWALLS = "Reading firewalls…"
const STOPPED_FIREWALL = "Changes apply when it starts."
export const RUNNING_FIREWALL = "Changes apply while it runs."
export const BUSY_DETAIL = "Another change to this computer is under way. You can change its firewall once that finishes."
export const NO_DEVICE = "This computer has no network device. It stays offline, and changing its firewall can't give it one."
export const LEGACY_DETAIL = "This computer's network was set before firewalls. Choose Offline, Restricted or Internet to manage it here."
export const UNKNOWN_DETAIL = "Caudra can't confirm which rules are in force. Until it can, you can only block internet access, and the computer can't start with wider access."
export const CHANGED_ELSEWHERE = "This computer's firewall changed elsewhere while you edited it. Review the latest rules, then apply yours again."
export const PROFILE_CHANGED = "This profile or the computers using it changed while you edited it. Review the latest, then apply again."
export const MACHINE_OFFLINE = "This machine is offline. Caudra can't change or confirm this firewall until it reconnects."
export const NOT_OFFLINE_ONLY = "Only Offline can apply until Caudra confirms the firewall."
const SAVED_AS_HOST = "Rules match names, not paths."
export const FIREWALLS_UNREADABLE = "Caudra couldn't read the firewalls."
export const UNSUPPORTED_TARGET = "The node didn't list this computer's boot, so reload before changing it."
export const UNREACHABLE_FIREWALL = "As last read. Its machine is offline, so Caudra can't confirm it."
export const CHANGE_FIREWALL = "Firewall…"
export const OUTDATED_NETWORK = "Set when it was created. Its machine's Caudra predates firewalls."

/** How far the page got reading a node's firewalls. */
export type FirewallsRead = "reading" | "failed" | "outdated" | "ready"

/** What a computer's firewall reads as: its pill, how much it matters, and what it means. */
export interface FirewallSummary {
  label: string
  tone: PillTone
  detail: string
  /** The mode its rules set, when the node told them. */
  mode: FirewallMode | null
}

export function firewallOutdated(machine: string): string {
  return `Update Caudra on ${machine} to change firewalls.`
}

const PROTOCOL_NAMES: Record<FirewallProtocol, string> = { tcp: "TCP", udp: "UDP" }
const STATUS_LABEL = { busy: "Busy", disabled: "No network", unknown: "Unconfirmed", reading: "Checking…" } as const
export const SERVICE_PORTS = { HTTPS: 443, HTTP: 80, SSH: 22 } as const

export type ServiceName = keyof typeof SERVICE_PORTS | "other"
export const SERVICES: ServiceName[] = ["HTTPS", "HTTP", "SSH", "other"]

export function serviceLabel(service: ServiceName): string {
  return service === "other" ? OTHER_PORT : `${service} (${SERVICE_PORTS[service]})`
}

function portsText(rule: Pick<FirewallRule, "port" | "end_port">): string {
  return rule.end_port === undefined || rule.end_port === rule.port ? String(rule.port) : `${rule.port}–${rule.end_port}`
}

/** The service a rule allows, as "HTTPS" for a well-known port and "TCP 8000–8100" for others. */
export function serviceText(rule: Pick<FirewallRule, "protocol" | "port" | "end_port">): string {
  const single = rule.end_port === undefined || rule.end_port === rule.port
  const known = (Object.keys(SERVICE_PORTS) as (keyof typeof SERVICE_PORTS)[]).find((name) => SERVICE_PORTS[name] === rule.port)
  if (single && rule.protocol === "tcp" && known) return known
  return `${PROTOCOL_NAMES[rule.protocol]} ${portsText(rule)}`
}

export function destinationText(rule: Pick<FirewallRule, "destination" | "subdomains">): string {
  if (rule.destination === PUBLIC) return "Any public address"
  return rule.subdomains ? `${rule.destination} and subdomains` : rule.destination
}

/** A host that a policy denies, which goes for the names below it too. */
export function deniedText(host: string): string {
  return destinationText({ destination: host, subdomains: true })
}

function ruleText(rule: FirewallRule): string {
  return `${destinationText(rule)} on ${serviceText(rule)}`
}

export function removeRuleLabel(rule: FirewallRule): string {
  return `Stop allowing ${ruleText(rule)}`
}

/** The ports typed in, as one port or a range, null when they are no ports 1 to 65535 in order. */
export function parsePorts(text: string): { port: number; end_port?: number } | null {
  const typed = text.trim()
  const range = RANGE.exec(typed)
  const [first, last] = range ? [Number(range[1]), Number(range[2])] : SINGLE.test(typed) ? [Number(typed), Number(typed)] : [NaN, NaN]
  if (!Number.isInteger(first) || first < MIN_PORT || last > MAX_PORT || last < first) return null
  return last === first ? { port: first } : { port: first, end_port: last }
}

function hostOf(url: string): string {
  try {
    return new URL(url).hostname.replace(BRACKETS, "")
  } catch {
    return ""
  }
}

/** A destination as typed, before the node checks it: a URL keeps only its host, and a leading `*.` asks for
 * subdomains. Says what it changed, so the person sees what is saved. */
export function typedDestination(text: string): { destination: string; subdomains: boolean; note: string | null } {
  let destination = text.trim()
  let note: string | null = null
  const host = SCHEME.test(destination) ? hostOf(destination) : ""
  if (host !== "") {
    destination = host
    note = `Saved as ${destination}. ${SAVED_AS_HOST}`
  }
  const subdomains = destination.startsWith(WILDCARD)
  if (subdomains) {
    destination = destination.slice(WILDCARD.length)
    note = `Saved as ${destination} and its subdomains.`
  }
  return { destination, subdomains, note }
}

/** What the add form asks for, before the node checks it. */
export interface RuleDraft {
  destination: string
  service: ServiceName
  protocol: FirewallProtocol
  ports: string
  subdomains: boolean
}

export const EMPTY_RULE: RuleDraft = { destination: "", service: "HTTPS", protocol: "tcp", ports: "", subdomains: false }

/** The rule `draft` asks for, with a note on what was changed, or why it can't be a rule. */
export function draftRule(draft: RuleDraft): { rule: FirewallRule; note: string | null } | { problem: string } {
  const typed = typedDestination(draft.destination)
  if (typed.destination === "") return { problem: ENTER_DESTINATION }
  const ports = draft.service === "other" ? parsePorts(draft.ports) : { port: SERVICE_PORTS[draft.service] }
  if (ports === null) return { problem: PORTS_PROBLEM }
  const protocol = draft.service === "other" ? draft.protocol : "tcp"
  return { rule: { destination: typed.destination, protocol, ...ports, subdomains: draft.subdomains || typed.subdomains }, note: typed.note }
}

/** `rules` as a policy of `mode`. Only Restricted keeps rules. */
export function policyOf(mode: FirewallMode, rules: FirewallRule[]): FirewallPolicy {
  return { version: POLICY_VERSION, mode, rules: mode === "restricted" ? rules : [] }
}

export const OFFLINE_POLICY: FirewallPolicy = policyOf("offline", [])

function covers(allowed: FirewallRule, rule: FirewallRule): boolean {
  if (allowed.protocol !== rule.protocol || allowed.port > rule.port || (allowed.end_port ?? allowed.port) < (rule.end_port ?? rule.port)) return false
  if (allowed.destination === PUBLIC) return true
  return allowed.destination === rule.destination && (allowed.subdomains || !rule.subdomains)
}

export function combinePresets(selected: FirewallPreset[]): FirewallPolicy {
  if (selected.length === 0) return OFFLINE_POLICY
  if (selected.length === 1) return selected[0]!.policy
  const rules: FirewallRule[] = []
  for (const preset of selected) {
    for (const rule of preset.policy.rules) {
      if (!rules.some((other) => covers(other, rule))) rules.push(rule)
    }
  }
  return policyOf("restricted", rules)
}

export function selectedPresets(catalog: FirewallPreset[], refs: PresetRef[], policy: FirewallPolicy): FirewallPreset[] | null {
  const selected = catalog.filter((preset) => refs.some((ref) => ref.id === preset.id && ref.version === preset.version))
  if (selected.length !== refs.length || (selected.length > 1 && selected.some((preset) => preset.policy.mode !== "restricted"))) return null
  return samePolicy(keepDenied(policy, combinePresets(selected)), policy) ? selected : null
}

function ruleKey(rule: FirewallRule): string {
  return [rule.destination, rule.protocol, rule.port, rule.end_port ?? rule.port, rule.subdomains].join("|")
}

export function samePolicy(a: FirewallPolicy, b: FirewallPolicy): boolean {
  return a.mode === b.mode && a.rules.length === b.rules.length && a.rules.every((rule, index) => ruleKey(rule) === ruleKey(b.rules[index]!)) && deniedOnlyBy(a, b).length === 0 && deniedOnlyBy(b, a).length === 0
}

/** The hosts that `policy` denies and `other` does not. */
function deniedOnlyBy(policy: FirewallPolicy | null, other: FirewallPolicy | null): string[] {
  const denied = other?.denied_hosts ?? []
  return (policy?.denied_hosts ?? []).filter((host) => !denied.some((held) => host === held || host.endsWith(`.${held}`)))
}

/** `next` with the hosts `policy` denies, which editing its mode and rules leaves alone. */
export function keepDenied(policy: FirewallPolicy, next: FirewallPolicy): FirewallPolicy {
  return policy.denied_hosts === undefined ? next : { ...next, denied_hosts: policy.denied_hosts }
}

/** What applying `next` changes from `saved`, one line each, empty when nothing changes. */
export function changeLines(saved: FirewallPolicy | null, next: FirewallPolicy): string[] {
  const mode = saved?.mode === next.mode ? [] : [saved === null ? `Sets ${MODE_LABEL[next.mode]}` : `Changes ${MODE_LABEL[saved.mode]} to ${MODE_LABEL[next.mode]}`]
  const websites = [
    ...deniedOnlyBy(next, saved).map((host) => `Blocks ${deniedText(host)}`),
    ...deniedOnlyBy(saved, next).map((host) => `Stops blocking ${deniedText(host)}`),
  ]
  if (next.mode !== "restricted") return [...mode, ...websites]
  const before = new Set((saved?.mode === "restricted" ? saved.rules : []).map(ruleKey))
  const after = new Set(next.rules.map(ruleKey))
  const kept = saved?.mode === "restricted" ? saved.rules : []
  return [
    ...mode,
    ...next.rules.filter((rule) => !before.has(ruleKey(rule))).map((rule) => `Allows ${ruleText(rule)}`),
    ...kept.filter((rule) => !after.has(ruleKey(rule))).map((rule) => `Stops allowing ${ruleText(rule)}`),
    ...websites,
  ]
}

const MODE_RANK: Record<FirewallMode, number> = { offline: 0, restricted: 1, internet: 2 }

/** The mode that `policy` amounts to, as Restricted without a rule reaches nothing. */
function reach(policy: FirewallPolicy): FirewallMode {
  return policy.mode === "restricted" && policy.rules.length === 0 ? "offline" : policy.mode
}

/** Whether `next` lets a computer reach anything `before` did not: a wider mode, a destination no rule allowed, or a host
 * it no longer denies. */
export function widens(before: FirewallPolicy, next: FirewallPolicy): boolean {
  if (reach(next) !== "offline" && deniedOnlyBy(before, next).length > 0) return true
  if (reach(next) !== reach(before)) return MODE_RANK[reach(next)] > MODE_RANK[reach(before)]
  return next.mode === "restricted" && next.rules.some((rule) => !before.rules.some((other) => covers(other, rule)))
}

function countText(count: number, one: string, many: string): string {
  return `${count} ${count === 1 ? one : many}`
}

/** What `policy` lets a computer reach, in a few sentences. */
export function effectiveText(policy: FirewallPolicy): string {
  const denied = policy.denied_hosts?.length ?? 0
  if (denied === 0 || reach(policy) === "offline") return allowedText(policy)
  return `${allowedText(policy)} ${countText(denied, "website stays", "websites stay")} blocked, whatever else is allowed.`
}

/** What the mode and the rules of `policy` allow. */
function allowedText(policy: FirewallPolicy): string {
  if (policy.mode === "offline") return "Nothing goes in or out. Its desktop and terminals keep working."
  if (policy.mode === "internet") return "TCP and UDP to any public address, except reserved name service ports. Private networks, cloud metadata and this machine stay blocked."
  if (policy.rules.some((rule) => rule.destination === PUBLIC)) return "Only the listed ports and destinations. Caudra allows DNS lookups for any name."
  if (policy.rules.length === 0) return "Nothing is allowed yet, so it stays offline until you add a destination."
  return `Only the listed destinations and ports are allowed. Caudra blocks lookups of other names.`
}

/** What a person agrees to when a computer starts with wider access than Offline. */
export function widerConsent(policy: FirewallPolicy): string {
  if (policy.mode === "internet") return "Let it reach any public address from the start."
  if (policy.rules.some((rule) => rule.destination === PUBLIC)) return "Allow the listed ports on any public address from the start."
  return `Let it reach ${countText(policy.rules.length, "listed destination", "listed destinations")} from the start.`
}

/** A policy's mode, with how many destinations Restricted allows. */
export function modeText(policy: FirewallPolicy): string {
  return policy.mode === "restricted" ? `${MODE_LABEL.restricted} · ${policy.rules.length}` : MODE_LABEL[policy.mode]
}

/** How the firewall of a computer stands, as `view` says. Without one, what its network was set to at creation only
 * when its node predates firewalls. */
export function firewallSummary(view: FirewallView | undefined, network: Computer["network"], read: FirewallsRead): FirewallSummary {
  const legacy = network === "managed" ? STATUS_LABEL.unknown : network === "none" ? MODE_LABEL.offline : MODE_LABEL.internet
  if (!view) {
    if (read === "outdated") return { label: legacy, tone: "muted", detail: OUTDATED_NETWORK, mode: null }
    if (read === "failed") return { label: STATUS_LABEL.unknown, tone: "error", detail: FIREWALLS_UNREADABLE, mode: null }
    return { label: STATUS_LABEL.reading, tone: "muted", detail: "", mode: null }
  }
  switch (view.status) {
    case "live":
    case "next_start":
      if (view.policy === null) break
      return { label: modeText(view.policy), tone: "muted", detail: view.status === "live" ? RUNNING_FIREWALL : STOPPED_FIREWALL, mode: view.policy.mode }
    case "busy":
      return { label: STATUS_LABEL.busy, tone: "busy", detail: BUSY_DETAIL, mode: null }
    case "disabled":
      return { label: STATUS_LABEL.disabled, tone: "muted", detail: NO_DEVICE, mode: "offline" }
    case "legacy":
      return { label: legacy, tone: "warn", detail: LEGACY_DETAIL, mode: null }
    case "unknown":
      break
  }
  return { label: STATUS_LABEL.unknown, tone: "error", detail: view.error ?? UNKNOWN_DETAIL, mode: null }
}

/** A computer's network as its details list it: the mode, and whether it is in force or waits for its next start. */
export function networkDetail(summary: FirewallSummary, status: FirewallStatus | undefined): string {
  if (status === "live") return `${summary.label}, in force`
  if (status === "next_start") return `${summary.label}, applies when it starts`
  return summary.detail === "" ? summary.label : `${summary.label}. ${summary.detail}`
}

/** The accessible name of a computer's firewall button. */
export function firewallLabel(name: string, summary: FirewallSummary): string {
  return `Firewall of ${name}: ${summary.label}`
}

export function sheetTitle(name: string): string {
  return `Firewall of ${name}`
}

export function targetOf(view: FirewallView): FirewallTarget | null {
  return view.boot === null || view.revision === null ? null : { id: view.id, boot: view.boot, revision: view.revision }
}

/** The computers that follow `profile`, as the node orders them. */
export function followersOf(profile: number, views: FirewallView[]): FirewallView[] {
  return views.filter((view) => view.profile === profile).sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
}

export function profileReview(profile: FirewallProfile, views: FirewallView[]): string {
  return JSON.stringify([profile.id, profile.revision, followersOf(profile.id, views).map(targetOf)])
}

/** Why changing a profile to `policy` would be refused on `view`, null when it would apply. */
export function followerProblem(view: FirewallView, policy: FirewallPolicy): string | null {
  if (targetOf(view) === null) return UNSUPPORTED_TARGET
  if (view.status === "busy") return BUSY_DETAIL
  if (view.status === "disabled") return NO_DEVICE
  if (view.status === "unknown" && policy.mode !== "offline") return view.error ?? UNKNOWN_DETAIL
  return null
}

/** How applying went on one computer, from what the node answered after. */
export function outcomeOf(view: FirewallView): { label: string; tone: PillTone; detail: string | null } {
  if (view.error !== null || view.status === "unknown") return { label: "Not confirmed", tone: "error", detail: view.error ?? UNKNOWN_DETAIL }
  if (view.status === "live") return { label: "In force", tone: "ok", detail: null }
  if (view.status === "next_start") return { label: "Applies at next start", tone: "muted", detail: null }
  return { label: view.status === "busy" || view.status === "disabled" ? STATUS_LABEL[view.status] : STATUS_LABEL.unknown, tone: "warn", detail: null }
}

/** What applying said, announced once it answered. */
export function appliedText(name: string, view: FirewallView, machine: string): string {
  if (view.error !== null || view.status === "unknown") return `${name}: ${view.error ?? UNKNOWN_DETAIL}`
  const mode = view.policy ? MODE_LABEL[view.policy.mode] : FIREWALL
  if (view.status === "live") return `${name} is ${mode}. ${machine} confirmed it.`
  return `${name} is saved as ${mode}. It applies when it starts.`
}

/** How a shared change went across the computers it reached. */
export function sharedText(results: FirewallView[]): string {
  const failed = results.filter((view) => outcomeOf(view).tone === "error").length
  if (results.length === 0) return "Saved. No computer uses this profile."
  if (failed === 0) return `Applied to ${countText(results.length, "computer", "computers")}.`
  return `Applied to ${results.length - failed} of ${countText(results.length, "computer", "computers")}. The others show why below.`
}

export function applyToText(count: number): string {
  return count === 0 ? "Save profile" : `Apply to ${countText(count, "computer", "computers")}`
}

export function usedByText(names: string[]): string {
  return names.length === 0 ? NOT_USED : `Used by ${names.join(", ")}`
}

export function profileOption(profile: FirewallProfile, users: number): string {
  return `${profile.name} · ${countText(users, "computer", "computers")}`
}

export function stopsFollowing(profile: string): string {
  return `Stops using the profile ${profile}.`
}

export function startsFollowing(profile: string): string {
  return `Uses the profile ${profile} and follows its changes.`
}

export function editProfileTitle(name: string): string {
  return `Edit ${name}`
}

export function removeProfileTitle(name: string): string {
  return `Delete ${name}?`
}

export function blockedText(name: string, machine: string): string {
  return `${name} is offline. ${machine} confirmed it.`
}

const REASON_TEXT: Record<FirewallDecision["reason"], string> = {
  offline: "The computer is offline.",
  protected_address: "Private, local and this machine's addresses are never reachable.",
  managed_dns: "Name lookups go through Caudra, so this port stays closed.",
  denied_host: "This firewall denies the name, whatever its rules allow.",
  internet: "Internet allows any public address.",
  rule: "",
  no_matching_rule: "No rule allows it.",
}

/** Why the node allowed or blocked a destination, naming the rule that allowed it. */
export function decisionText(decision: FirewallDecision, policy: FirewallPolicy): string {
  const rule = decision.rule === null ? undefined : policy.rules[decision.rule]
  return decision.reason === "rule" && rule ? `Matches ${ruleText(rule)}.` : REASON_TEXT[decision.reason]
}

/** What the node said when a new rule was already covered, null when it adds something. */
export function coveredText(review: FirewallReview, policy: FirewallPolicy, added: number): string | null {
  const warning = review.warnings.find((candidate) => candidate.rule === added)
  const earlier = warning && policy.rules[warning.covered_by]
  return earlier ? `${ruleText(earlier)} already allows this, so nothing was added.` : null
}
