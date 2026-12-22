import { z } from "zod"

import { firewallPolicySchema, followersOf, presetSchema, type FirewallCatalog, type FirewallPolicy, type FirewallProfile, type FirewallView } from "@/computers/firewall"
import { outcomeSchema } from "@/hub-provider-accounts/api"
import { outcomeReason } from "@/hub-provider-accounts/text"
import { Refused, signedIn } from "@/lib/api"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import type { PillTone } from "@/lib/state-tone"
import type { Fetch, TokenStorage } from "@/store/shell"

export const HUB_FIREWALL_PATH = "/api/hub-firewall"
const PROFILES_PATH = `${HUB_FIREWALL_PATH}/profiles`
const IMPORT_PATH = `${HUB_FIREWALL_PATH}/import`
const JSON_TYPE = "application/json"
/** How the hub refuses a change made against profiles that moved on since they were read. */
const STALE_STATUS = 412

const NO_REASON = "no reason given"
const RETRYING = "Retrying automatically."
const TRAILING_STOP = /\.$/

const HOLDER_STATUSES = ["applied", "updating", "offline", "failed", "unreviewed"] as const

/** How one computer took a hub profile: `ComputerOutcome` in `caudra-computer/src/registry/network.rs`. */
const computerOutcomeSchema = z.object({ id: z.string(), name: z.string(), status: z.string(), error: z.string().optional() })
/** One of the hub's firewall profiles: `HubFirewallProfile` in `caudra-serve/src/link/hub_firewall.rs`. */
const hubProfileSchema = z.object({
  id: z.string(),
  name: z.string(),
  policy: firewallPolicySchema,
  presets: z.string().optional(),
  revision: z.number(),
  digest: z.string(),
  updated_ms: z.number(),
  all_nodes: z.boolean().default(false),
  imported_from: z.object({ node: z.string(), profile: z.number(), revision: z.number() }).optional(),
})
/** A machine that holds a hub profile, given by name or for all machines, and what it last said of it. */
const holderSchema = z.object({
  node: nodeIdSchema,
  assigned: z.boolean(),
  status: z.enum(HOLDER_STATUSES).catch("offline"),
  reported_revision: z.number().optional(),
  reason: z.string().optional(),
  /** Whether the machine, linked now, tries again a while after it failed. */
  retrying: z.boolean().optional(),
  computers: z.array(computerOutcomeSchema).default([]),
  at_ms: z.number().optional(),
})
const listingSchema = z.object({
  revision: z.string(),
  profiles: z.array(z.object({ profile: hubProfileSchema, holders: z.array(holderSchema) })),
  presets: z.array(presetSchema).optional(),
})
const profileReplySchema = z.object({ revision: z.string(), profile: hubProfileSchema, results: z.array(outcomeSchema).default([]) })
const refusalSchema = z.object({ kind: z.string() })

export type HubProfile = z.infer<typeof hubProfileSchema>
export type HubHolder = z.infer<typeof holderSchema>
export type HolderStatus = (typeof HOLDER_STATUSES)[number]
export type ListedHubProfile = z.infer<typeof listingSchema>["profiles"][number]
export type HubFirewallListing = z.infer<typeof listingSchema>
export type HubProfileReply = z.infer<typeof profileReplySchema>

export interface NewHubProfile {
  name: string
  policy: FirewallPolicy
  all_nodes: boolean
}

/** What a save changes of a hub profile. What it leaves out stays. */
export interface HubProfileChange {
  name?: string
  policy?: FirewallPolicy
  all_nodes?: boolean
  /** The computers of each machine, by node, whose access change the person saving reviewed. A machine holds back rules
   * that let a computer outside its list reach more. */
  reviewed?: Record<string, string[]>
}

/** Why the hub refused a change, and whether it was because its profiles moved on since they were read. */
export interface HubRefusal {
  message: string
  kind: string | null
  stale: boolean
}

export interface HubFirewallApi {
  read: (signal?: AbortSignal) => Promise<HubFirewallListing>
  create: (profile: NewHubProfile) => Promise<HubProfileReply>
  /** Changes profile `id` while the hub's profiles are still at `revision`. */
  update: (revision: string, id: string, change: HubProfileChange) => Promise<HubProfileReply>
  /** Deletes profile `id` while the hub's profiles are still at `revision`. Its machines keep their copies, detached. */
  remove: (revision: string, id: string) => Promise<HubProfileReply>
  /** Moves `node`'s own profile `profile`, at `revision`, to the hub, which gives it back to the node as the hub's. */
  importProfile: (node: NodeId, profile: number, revision: number) => Promise<HubProfileReply>
}

const profilePath = (id: string) => `${PROFILES_PATH}/${encodeURIComponent(id)}`

/** The hub's firewall profiles, as the signed-in browser. */
export function hubFirewallApi(fetch: Fetch, storage: TokenStorage): HubFirewallApi {
  const send = signedIn(fetch, storage)
  const json = async (path: string, method: string, body: unknown, revision?: string) => {
    const headers: Record<string, string> = { "Content-Type": JSON_TYPE, ...(revision === undefined ? {} : { "If-Match": `"${revision}"` }) }
    return profileReplySchema.parse(await (await send(path, { method, headers, ...(body === undefined ? {} : { body: JSON.stringify(body) }) })).json())
  }
  return {
    read: async (signal) => listingSchema.parse(await (await send(HUB_FIREWALL_PATH, { signal })).json()),
    create: (profile) => json(PROFILES_PATH, "POST", profile),
    update: (revision, id, change) => json(profilePath(id), "PUT", change, revision),
    remove: (revision, id) => json(profilePath(id), "DELETE", undefined, revision),
    importProfile: (node, profile, revision) => json(IMPORT_PATH, "POST", { node, profile, revision }),
  }
}

export function hubRefusal(error: unknown): HubRefusal {
  if (!(error instanceof Refused)) return { message: error instanceof Error ? error.message : String(error), kind: null, stale: false }
  const said = refusalSchema.safeParse(error.details)
  return { message: error.message, kind: said.success ? said.data.kind : null, stale: error.status === STALE_STATUS }
}

export const HUB_PROFILES = "Hub profiles"
export const HUB_PROFILES_DETAIL = "Rules this hub gives to machines. Each machine applies them to its computers that use them. Change them only here."
export const NEW_HUB_PROFILE = "New hub profile"
export const MACHINES = "Machines"
export const MACHINES_DETAIL = "Machines that get this profile. Their computers can then use it."
export const ALL_MACHINES = "All machines"
export const ALL_MACHINES_DETAIL = "This hub and every machine it manages, including ones it manages later."
export const THIS_HUB = "This hub"
export const NO_MANAGED_MACHINES = "This hub manages no other machine yet."
export const LOADING_HUB_PROFILES = "Reading hub profiles…"
export const NO_HUB_PROFILES = "No hub profiles yet. Create one, or move a machine's profile here."
export const SAVE = "Save"
export const SAVING = "Saving…"
export const EDIT = "Edit"
export const EDIT_ON_HUB = "Edit on hub"
export const KEEP_LOCAL = "Use as local profile"
export const REPLACE_WITH = "Replace with…"
export const MOVE_TO_HUB = "Move to hub"
export const MOVING = "Moving…"
export const DELETE = "Delete"
export const REFRESH = "Refresh"
export const DELETE_HUB_PROFILE_DETAIL = "Machines keep its rules as a detached profile, so their computers keep the same access."
export const STALE_HUB_PROFILES = "The hub's profiles changed while you edited. Review the latest, then save again."
export const HUB_PROFILE_CHANGED = "Someone changed this profile while you edited it. Review the latest, then save again."
export const STALE_MACHINES = "The machines that get this profile changed while you edited. Review them, then save again."
export const NAME_TAKEN = "Another hub profile has this name."
export const PROFILE_GONE = "This hub no longer keeps this profile. Someone deleted it while you edited."
export const MANAGED_ELSEWHERE = "Another hub manages this profile."
export const HUB_COPY = "Read-only. It changes only on the hub."
export const RESULTS = "Status on each machine"
export const NO_RESULTS = "No machine gets this profile."
export const NOT_MOVABLE = "Only this machine's own profiles move to the hub."
export const STILL_USED = "Computers still use it."
export const HOLDER_LABELS: Record<HolderStatus, string> = { applied: "Applied", updating: "Updating", offline: "Pending (offline)", failed: "Failed", unreviewed: "Needs review" }
export const HOLDER_TONES: Record<HolderStatus, PillTone> = { applied: "ok", updating: "busy", offline: "muted", failed: "error", unreviewed: "warn" }
export const UNKNOWN_USAGE = "This hub doesn't know yet which of its computers use the profile."
export const ON_RECONNECT = "When it reconnects"
export const UNREACHABLE_CONSENT = "Apply these rules on machines this hub can't reach now, once they reconnect."
export const REVIEW_AGAIN = "These rules give more access to computers nobody reviewed, so their machines keep the old rules for them. Review the computers below, then save."
export const SOURCE_LABELS = { hub: "Hub", detached: "Detached from hub" } as const
export const SOURCE_DETAILS = {
  hub: "The hub manages this profile. Edit it on the hub.",
  detached: "The hub no longer gives this machine this profile. It keeps its rules until you use it as a local profile or replace it.",
} as const
export const HUB_GROUP = "Hub"
export const LOCAL_GROUP = "This machine"
export const BULK_DONE = { move: "Moved", remove: "Deleted" } as const

export type ProfileBulkAction = keyof typeof BULK_DONE

function countText(count: number, one: string, many: string): string {
  return `${count} ${count === 1 ? one : many}`
}

/** How `holder` stands with `profile`: a report of an older revision reads as still on its way. */
export function holderStatus(holder: HubHolder, profile: Pick<HubProfile, "revision">): HolderStatus {
  const current = holder.reported_revision === profile.revision
  if (current && (holder.status === "applied" || holder.status === "failed" || holder.status === "unreviewed")) return holder.status
  return holder.status === "offline" ? "offline" : "updating"
}

/** What `holder`'s pill says on hover or tap, for `machine`. */
export function holderDetail(machine: string, holder: HubHolder, status: HolderStatus): string {
  if (status === "applied") return `${machine} applied it.`
  if (status === "failed") return `${machine} couldn't apply it: ${(holder.reason ?? NO_REASON).replace(TRAILING_STOP, "")}.${holder.retrying ? ` ${RETRYING}` : ""}`
  if (status === "offline") return `${machine} is offline. It applies the profile when it reconnects.`
  if (status === "unreviewed") return `${machine} kept the old rules on computers nobody reviewed, as these rules give them more access. Open the profile to review them.`
  return `Waiting for ${machine} to apply it.`
}

/** How far a hub profile reaches: its machines and the computers they last said use it. */
export function usedOnText(listed: Pick<ListedHubProfile, "holders">): string {
  if (listed.holders.length === 0) return "Not given to any machine."
  const computers = listed.holders.reduce((sum, holder) => sum + holder.computers.length, 0)
  return `Used on ${countText(listed.holders.length, "machine", "machines")} · ${countText(computers, "computer", "computers")}`
}

/** The computers `holder` said took `profile` at its current revision, as firewall views, none while it is on its way. */
export function holderComputers(holder: HubHolder, profile: Pick<HubProfile, "revision">): FirewallView[] {
  return holder.reported_revision === profile.revision ? reportedComputers(holder) : []
}

/** Which computers on one machine use a hub profile, and whether the page can reach the machine to say for sure. */
export interface MachineUsage {
  reachable: boolean
  /** Whether the page read the machine's computers or the machine reported them, so `followers` is all of them. */
  known: boolean
  followers: FirewallView[]
}

/** Which computers on `holder`'s machine use hub profile `id`: as its `catalog` says, read now while `reachable` or
 * earlier while not, else as the machine last reported. */
export function machineUsage(id: string, holder: HubHolder, catalog: FirewallCatalog | null, reachable: boolean): MachineUsage {
  if (catalog?.state === "ready") {
    const mirror = mirrorOf(catalog.profiles, id)
    return { reachable, known: true, followers: mirror ? followersOf(mirror.id, catalog.computers) : [] }
  }
  return { reachable: false, known: holder.reported_revision !== undefined, followers: reportedComputers(holder) }
}

export function unreachableText(machine: string): string {
  return `${machine} isn't reachable now. It applies these rules when it reconnects.`
}

export function lastSeenOn(machine: string): string {
  return `Computers last seen using it on ${machine}`
}

/** The computers `holder` last said took a profile, as firewall views. */
function reportedComputers(holder: HubHolder): FirewallView[] {
  return holder.computers.map((computer) => ({
    id: computer.id,
    name: computer.name,
    boot: null,
    revision: null,
    profile: null,
    policy: null,
    status: computer.status === "live" || computer.status === "next_start" || computer.status === "busy" || computer.status === "disabled" ? computer.status : "unknown",
    error: computer.error ?? null,
  }))
}

/** The hub profile `id` lists, if it lists it. */
export function listedProfile(listing: HubFirewallListing | null, id: string): ListedHubProfile | undefined {
  return listing?.profiles.find((listed) => listed.profile.id === id)
}

/** The hub profile a node's `profile` copies, when the hub that copied it is this one. */
export function hubOriginOf(listing: HubFirewallListing | null, profile: Pick<FirewallProfile, "source">): ListedHubProfile | undefined {
  return profile.source && profile.source.kind !== "local" ? listedProfile(listing, profile.source.profile) : undefined
}

/** A machine's copy of hub profile `id` among its `profiles`. */
export function mirrorOf(profiles: readonly FirewallProfile[], id: string): FirewallProfile | undefined {
  return profiles.find((profile) => profile.source?.kind === "hub" && profile.source.profile === id)
}

export function affectedOn(machine: string): string {
  return `Computers this changes on ${machine}`
}

/** Whether profile `name` is free among the hub's, other than `id`'s own. */
export function nameFree(listing: HubFirewallListing | null, name: string, id: string | null): boolean {
  const wanted = name.trim().toLowerCase()
  return !(listing?.profiles.some((listed) => listed.profile.id !== id && listed.profile.name.toLowerCase() === wanted) ?? false)
}

export function editHubProfileTitle(name: string): string {
  return `Edit ${name} on the hub`
}

export function deleteHubProfileTitle(name: string): string {
  return `Delete ${name} from the hub?`
}

export function moveTitle(count: number): string {
  return `Move ${countText(count, "profile", "profiles")} to the hub?`
}

export const MOVE_DETAIL = "Each becomes a hub profile given back to its machine. Their computers keep the same access. After this, edit them only on the hub."

export function removeTitle(count: number): string {
  return `Delete ${countText(count, "profile", "profiles")}?`
}

export function savedText(name: string): string {
  return `Saved ${name}.`
}

/** Why moving a profile to the hub didn't finish, from the hub's `reply`: the hub made it, but `machine` refused to take
 * it back, so it keeps its own. `null` when the machine took it. */
export function moveRefusal(reply: Pick<HubProfileReply, "results">, machine: string): string | null {
  const refused = reply.results.find((result) => result.outcome === "refused" || result.outcome === "conflict")
  if (!refused) return null
  const why = outcomeReason(refused)
  return `Created on the hub, but couldn't assign it to ${machine}${why ? `: ${why.replace(TRAILING_STOP, "")}` : ""}. It keeps using its own profile.`
}

export const REVIEWED_LINE = "Lets the computers held back take these rules"
export const ALL_MACHINES_ON = "Gives it to all machines"
export const ALL_MACHINES_OFF = "Gives it only to the machines chosen"

export function renamedLine(name: string): string {
  return `Renames it ${name}`
}

/** What a save changes of which machines get a profile, by label: those it `add`s and `remove`s, and whether it goes to
 * all of them, `null` when that stays. */
export function machineLines(plan: { add: readonly { label: string }[]; remove: readonly { label: string }[] }, allNodes: boolean | null): string[] {
  const labels = (rows: readonly { label: string }[]) => rows.map((row) => row.label).join(", ")
  return [
    ...(allNodes === null ? [] : [allNodes ? ALL_MACHINES_ON : ALL_MACHINES_OFF]),
    ...(plan.add.length > 0 ? [`Gives it to ${labels(plan.add)}`] : []),
    ...(plan.remove.length > 0 ? [`Takes it off ${labels(plan.remove)}`] : []),
  ]
}

export function keptText(name: string): string {
  return `${name} is now this machine's own profile.`
}

export function replaceTitle(name: string): string {
  return `Replace ${name}`
}

export const REPLACE_DETAIL = "Its computers switch to the profile you choose and follow its changes. Then this profile is deleted."
export const REPLACE_NONE = "This machine has no other profile yet. Create one first."
export const REPLACE_USING = "Use instead"
export const REPLACE = "Replace"
export const REPLACING = "Replacing…"
export const BULK_REMOVE_DETAIL = "Profiles that computers still use stay. This can't be undone."

export function replacedText(name: string, count: number): string {
  return count === 0 ? `Deleted ${name}.` : `Switched ${countText(count, "computer", "computers")} and deleted ${name}.`
}

/** `name` on `machine`, as a bulk outcome names a profile when several machines are listed. */
export function onMachine(name: string, machine: string | null): string {
  return machine === null ? name : `${name} · ${machine}`
}
