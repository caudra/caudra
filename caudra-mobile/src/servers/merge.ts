import type { Draft } from "@/composer/draft"
import { devicePath } from "@/devices/api"
import { Refused, type Send } from "@/lib/api"
import { nodeIdSchema } from "@/lib/node"
import { NOTIFICATIONS_PATH, notificationsSchema, sessionNotificationsPath, silenced } from "@/push/policy"
import type { AppState, AppStore } from "@/store"
import { DEVICE_TOKEN, type TokenStorage } from "@/store/shell"
import { DELETE_KEY, STATUS_KEY } from "~/push/registration"
import { pairedKind } from "~/servers/address"
import type { ServerRecord } from "~/servers/registry"
import type { ServerFiles } from "~/servers/server-files"
import { PAIRING, SIGNED_IN_AT, storedPairing } from "~/servers/trust"

export const MERGED = "Now using one entry for both addresses."
export const PAIRED_AGAIN = `Already paired with this server. ${MERGED}`
export const NOT_SIGNED_OUT = "The server did not confirm that it signed out the other entry's device. If Devices still lists it, sign it out there."
export const SAME_SERVER = "These are the same server"
export const MERGE = "Merge"
/** What belongs to one sign-in or to one device's push registration, and so never moves to another entry. */
const OWN_KEYS: ReadonlySet<string> = new Set([DEVICE_TOKEN, PAIRING, SIGNED_IN_AT, STATUS_KEY, DELETE_KEY])
const NOT_FOUND = 404
const DEFAULT_COMPLETIONS = "sound"
const NEVER_ONLINE = -1

type Notifications = ReturnType<typeof notificationsSchema.parse>

/** What a merge needs of an entry it drops: requests as its own device, and that device's sign-out. */
export interface Leaving {
  request: Send
  signOut: () => Promise<void>
  /** Its device on the hub, from its pairing. */
  device: string | null
}

/** The hub server `storage` holds a pairing with, or null for a server too old to name itself. */
export function hubOf(storage: TokenStorage): string | null {
  const stored = storedPairing(storage)
  return stored.kind === "paired" ? stored.pairing.server : null
}

export function deviceOf(storage: TokenStorage): string | null {
  const stored = storedPairing(storage)
  return stored.kind === "paired" ? stored.pairing.device : null
}

/** The entries that reach one hub, two or more to a group, in the order they are listed. */
export function sameServerGroups(servers: readonly ServerRecord[], storageFor: (id: string) => TokenStorage): ServerRecord[][] {
  const groups = new Map<string, ServerRecord[]>()
  for (const server of servers) {
    const hub = hubOf(storageFor(server.id))
    if (hub !== null) groups.set(hub, [...(groups.get(hub) ?? []), server])
  }
  return [...groups.values()].filter((group) => group.length > 1)
}

function pairedAtConnect(server: ServerRecord, storage: TokenStorage): boolean {
  const at = storage.getItem(SIGNED_IN_AT) ?? server.lastWorking
  if (at === null) return false
  return (server.addresses.find((address) => address.url === at)?.kind ?? pairedKind(at)) === "connect"
}

/** Which of `group` a merge keeps: the one reached last, else one signed in at a `caudra connect` address, else the one shown, else the first. */
export function keptOf(group: readonly ServerRecord[], storageFor: (id: string) => TokenStorage, activeId: string | null): ServerRecord {
  const rank = (server: ServerRecord) => [server.lastOnline ?? NEVER_ONLINE, Number(pairedAtConnect(server, storageFor(server.id))), Number(server.id === activeId)]
  return group.toSorted((first, second) => {
    const [a, b] = [rank(first), rank(second)]
    const differs = a.findIndex((value, index) => value !== b[index])
    return differs === -1 ? 0 : b[differs]! - a[differs]!
  })[0]!
}

/** `kept` with the addresses of `dropped` it lacks after its own, its own last working address, and its own name, else the first one chosen for `dropped`. */
export function mergedRecord(kept: ServerRecord, dropped: readonly ServerRecord[]): ServerRecord {
  const addresses = [...kept.addresses]
  for (const address of dropped.flatMap((server) => server.addresses)) {
    if (!addresses.some(({ url }) => url === address.url)) addresses.push(address)
  }
  const label = kept.label ?? dropped.find((server) => server.label !== undefined)?.label
  const hostName = kept.hostName ?? dropped.find((server) => server.hostName !== undefined)?.hostName
  return { ...kept, addresses, ...(label !== undefined && { label }), ...(hostName !== undefined && { hostName }) }
}

/** Copies what `from` keeps on the phone and `to` does not hold yet, such as drafts, layouts and whether notifications are on, but no sign-in. */
export function carryItems(from: ReadonlyMap<string, string>, to: TokenStorage) {
  for (const [key, value] of from) {
    if (!OWN_KEYS.has(key) && to.getItem(key) === null) to.setItem(key, value)
  }
}

function written(draft: Draft | undefined): boolean {
  return draft !== undefined && (draft.text !== "" || draft.attachments.length > 0)
}

/**
 * Moves into the live store `to` what the entry `from` would lose: the
 * prompts it waits to send, held after `to`'s own and each once, and its
 * draft for each session `to` has none for. Session ids are the hub's, so
 * they mean the same in both. Its other preferences stay behind. False when
 * `to` could not save the prompts, and then nothing moved.
 */
export function carryHeld(from: Pick<AppState, "outbox" | "drafts">, to: AppStore): boolean {
  if (from.outbox.length > 0 && !to.getState().adoptHeld(from.outbox)) return false
  for (const [sessionId, draft] of Object.entries(from.drafts)) {
    if (written(draft) && !written(to.getState().drafts[sessionId])) to.getState().setDraft(sessionId, draft)
  }
  return true
}

/** Copies the prompts waiting to be sent and the offline copy, where `to` has none. `to` must have no store open yet, which would not read them. */
export function carryFiles(from: ServerFiles, to: ServerFiles) {
  for (const kind of ["outbox", "snapshot"] as const) {
    const text = from[kind].read()
    if (text !== null && to[kind].read() === null) to[kind].write(text)
  }
}

async function notificationsOf(send: Send): Promise<Notifications> {
  return notificationsSchema.parse(await (await send(NOTIFICATIONS_PATH)).json())
}

function put(send: Send, path: string, body: unknown) {
  return send(path, { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
}

/**
 * Gives the device `to` signs in as the notification settings the hub keeps
 * for the device `from` signs in as, where `to` has none of its own: quiet
 * hours and how finished turns arrive while its own are the defaults, and
 * each session `from` mutes or snoozes that `to` leaves alone.
 */
export async function carryNotifications(from: Send, to: Send, now = Date.now()) {
  const [old, current] = await Promise.all([notificationsOf(from), notificationsOf(to)])
  const isDefault = (policy: Notifications) => policy.quiet_hours === null && policy.completions === DEFAULT_COMPLETIONS
  const settled = new Set(current.sessions.map(({ session }) => session))
  const sessions = old.sessions.flatMap(({ node, session, muted, snoozed_until }) => {
    const parsed = nodeIdSchema.safeParse(node)
    return parsed.success && !settled.has(session) && silenced({ muted, snoozedUntil: snoozed_until }, now) ? [{ path: sessionNotificationsPath(parsed.data, session), muted, snoozed_until }] : []
  })
  await Promise.all([
    ...(isDefault(current) && !isDefault(old) ? [put(to, NOTIFICATIONS_PATH, { quiet_hours: old.quiet_hours, completions: old.completions })] : []),
    ...sessions.map(({ path, muted, snoozed_until }) => put(to, path, { muted, snoozed_until })),
  ])
}

/** Whether `work` succeeds within `ms`. */
export async function within(work: Promise<unknown>, ms: number): Promise<boolean> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const expired = new Promise<false>((resolve) => { timer = setTimeout(() => resolve(false), ms) })
  try {
    return await Promise.race([work.then(() => true, () => false), expired])
  } finally {
    clearTimeout(timer)
  }
}

async function signOutDevice(send: Send, device: string) {
  try {
    await send(devicePath(device), { method: "DELETE" })
  } catch (error) {
    if (!(error instanceof Refused && error.status === NOT_FOUND)) throw error
  }
}

/**
 * Moves the notification settings of `leaving`'s device to the device
 * `staying` signs in as, then signs `leaving`'s device out of the hub, which
 * ends its push registration there. The sign-out goes through `staying`
 * first, which reaches the hub now, and through `leaving`'s own addresses
 * only when that fails. Each step waits at most `waitMs`. True once the hub
 * confirmed the sign-out.
 */
export async function retire(leaving: Leaving, staying: Send, waitMs: number): Promise<boolean> {
  const carried = await within(carryNotifications(leaving.request, staying), waitMs)
  if (!carried) console.debug("Caudra kept no notification settings from the entry it merged")
  const { device } = leaving
  if (device !== null && await within(signOutDevice(staying, device), waitMs)) return true
  return within(leaving.signOut(), waitMs)
}
