import { expect, test } from "bun:test"

import type { Send } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import { NOTIFICATIONS_PATH, sessionNotificationsPath } from "@/push/policy"
import { DEVICE_TOKEN, type TokenStorage } from "@/store/shell"
import { PREFERENCE_KEY, STATUS_KEY } from "~/push/registration"
import type { ServerRecord } from "~/servers/registry"
import { PAIRING, SIGNED_IN_AT } from "~/servers/trust"

import { carryItems, carryNotifications, keptOf, mergedRecord, retire, sameServerGroups } from "./merge"

const HUB = "hub-1"
const OTHER_HUB = "hub-2"
const TAILNET = "http://100.64.0.1:22837"
const CONNECT = "https://abc.quiet-otter.eu.d.caudra.net"
const LAN = "http://192.168.1.20:22837"
const OLD_DEVICE = "old-device"
const DRAFTS_KEY = "caudra-composer-drafts-v1"
const DRAFTS = "{\"s1\":{\"text\":\"half a prompt\"}}"
const SESSION = "session-1"
const LATER_SESSION = "session-2"
const NOW = 1_800_000_000_000
const WAIT_MS = 1000
const OFFLINE = "Network request failed"
const MACHINE = "workstation"

function storage(items: Record<string, string> = {}): TokenStorage & { items: Map<string, string> } {
  const held = new Map(Object.entries(items))
  return { items: held, getItem: (key) => held.get(key) ?? null, setItem: (key, value) => void held.set(key, value), removeItem: (key) => void held.delete(key) }
}

function paired(server: string, device = OLD_DEVICE, signedInAt?: string) {
  return storage({ [PAIRING]: JSON.stringify({ server, device, key: "key" }), ...(signedInAt && { [SIGNED_IN_AT]: signedInAt }) })
}

function record(id: string, url: string, extra: Partial<ServerRecord> = {}): ServerRecord {
  return { id, name: new URL(url).host, addresses: [{ kind: url.startsWith("https") ? "connect" : "tailscale", url }], lastWorking: url, ...extra }
}

test("entries group by the hub their pairing names, and one without a pairing stays alone", () => {
  const storages: Record<string, TokenStorage> = { a: paired(HUB), b: paired(HUB), c: paired(OTHER_HUB), d: storage() }
  const servers = [record("a", TAILNET), record("c", LAN), record("b", CONNECT), record("d", LAN)]

  expect(sameServerGroups(servers, (id) => storages[id]!).map((group) => group.map(({ id }) => id))).toEqual([["a", "b"]])
})

test.each([
  ["the one reached last, even off the connect address", { lastOnline: NOW }, {}, "a"],
  ["the one reached last", {}, { lastOnline: NOW }, "b"],
  ["with neither reached yet, the one signed in at the connect address", {}, {}, "b"],
])("a merge keeps %s", (_, first, second, kept) => {
  const storages: Record<string, TokenStorage> = { a: paired(HUB, OLD_DEVICE, TAILNET), b: paired(HUB, OLD_DEVICE, CONNECT) }
  const group = [record("a", TAILNET, first), record("b", CONNECT, second)]

  expect(keptOf(group, (id) => storages[id]!, null).id).toBe(kept)
})

test("with nothing else to tell them apart, a merge keeps the entry shown", () => {
  const group = [record("a", LAN), record("b", LAN)]

  expect(keptOf(group, () => paired(HUB), "b").id).toBe("b")
})

test("the merged entry holds every address once and keeps its own last working one", () => {
  const kept = record("new", CONNECT, { addresses: [{ kind: "connect", url: CONNECT }, { kind: "direct", url: LAN }] })
  const dropped = record("old", TAILNET, { addresses: [{ kind: "tailscale", url: TAILNET }, { kind: "direct", url: LAN }] })

  expect(mergedRecord(kept, [dropped])).toEqual({ ...kept, addresses: [{ kind: "connect", url: CONNECT }, { kind: "direct", url: LAN }, { kind: "tailscale", url: TAILNET }] })
})

test.each([
  ["the kept entry's own name", { label: "Desk" }, { label: "Laptop" }, "Desk"],
  ["the name chosen for the dropped entry", {}, { label: "Laptop" }, "Laptop"],
  ["no name when none was chosen", {}, {}, undefined],
])("a merge keeps %s", (_, keptExtra: Partial<ServerRecord>, droppedExtra: Partial<ServerRecord>, label) => {
  const merged = mergedRecord(record("a", CONNECT, keptExtra), [record("b", TAILNET, { ...droppedExtra, hostName: MACHINE })])

  expect([merged.label, merged.hostName]).toEqual([label, MACHINE])
})

test("carrying moves drafts and the notification choice but no sign-in and no push state", () => {
  const from = new Map([[DEVICE_TOKEN, "old-token"], [PAIRING, "old-pairing"], [SIGNED_IN_AT, TAILNET], [STATUS_KEY, "on"], [PREFERENCE_KEY, "true"], [DRAFTS_KEY, DRAFTS]])
  const to = storage({ [DEVICE_TOKEN]: "new-token", [PAIRING]: "new-pairing", [SIGNED_IN_AT]: CONNECT })

  carryItems(from, to)

  expect(Object.fromEntries(to.items)).toEqual({ [DEVICE_TOKEN]: "new-token", [PAIRING]: "new-pairing", [SIGNED_IN_AT]: CONNECT, [PREFERENCE_KEY]: "true", [DRAFTS_KEY]: DRAFTS })
})

function hub(replies: Record<string, unknown>, sent: Array<[string, unknown]>): Send {
  return async (path, init) => {
    if (init?.method === "PUT") {
      sent.push([path, JSON.parse(String(init.body))])
      return Response.json({})
    }
    return Response.json(replies[path])
  }
}

test("notification settings move to a device that has none of its own", async () => {
  const quiet = { start: 1320, end: 420, time_zone: "Europe/Berlin" }
  const sent: Array<[string, unknown]> = []
  const from = hub({ [NOTIFICATIONS_PATH]: { quiet_hours: quiet, completions: "digest", sessions: [
    { node: SELF_NODE, session: SESSION, muted: true, snoozed_until: null },
    { node: SELF_NODE, session: LATER_SESSION, muted: false, snoozed_until: NOW - 1 },
  ] } }, [])
  const to = hub({ [NOTIFICATIONS_PATH]: { quiet_hours: null, completions: "sound", sessions: [] } }, sent)

  await carryNotifications(from, to, NOW)

  expect(sent).toEqual([
    [NOTIFICATIONS_PATH, { quiet_hours: quiet, completions: "digest" }],
    [sessionNotificationsPath(SELF_NODE, SESSION), { muted: true, snoozed_until: null }],
  ])
})

test("a device with its own notification settings keeps them", async () => {
  const sent: Array<[string, unknown]> = []
  const own = { quiet_hours: null, completions: "silent", sessions: [{ node: SELF_NODE, session: SESSION, muted: false, snoozed_until: NOW + 1 }] }
  const from = hub({ [NOTIFICATIONS_PATH]: { quiet_hours: null, completions: "digest", sessions: [{ node: SELF_NODE, session: SESSION, muted: true, snoozed_until: null }] } }, [])

  await carryNotifications(from, hub({ [NOTIFICATIONS_PATH]: own }, sent), NOW)

  expect(sent).toEqual([])
})

const noSettings: Send = async () => Response.json({ quiet_hours: null, completions: "sound", sessions: [] })

test("retiring signs the old device out through the entry that stays", async () => {
  const deleted: string[] = []
  const staying: Send = async (path, init) => {
    if (init?.method === "DELETE") deleted.push(path)
    return noSettings(path, init)
  }
  let ownSignOut = false

  const signedOut = await retire({ request: noSettings, signOut: async () => { ownSignOut = true }, device: OLD_DEVICE }, staying, WAIT_MS)

  expect(signedOut).toBe(true)
  expect(deleted).toEqual([`/api/devices/${OLD_DEVICE}`])
  expect(ownSignOut).toBe(false)
})

test.each([
  ["its own sign-out goes through", async () => undefined, true],
  ["its own sign-out fails too", async () => { throw new TypeError(OFFLINE) }, false],
])("when the hub refuses the sign-out through the entry that stays, the old entry tries itself, and %s", async (_, signOut, expected) => {
  const staying: Send = async (path, init) => {
    if (init?.method === "DELETE") throw new TypeError(OFFLINE)
    return noSettings(path, init)
  }
  const offline: Send = async () => { throw new TypeError(OFFLINE) }

  expect(await retire({ request: offline, signOut, device: OLD_DEVICE }, staying, WAIT_MS)).toBe(expected)
})
