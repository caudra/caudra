import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import { DIRECT_VIA, directViaSchema, ROUTE_PATHS } from "@/lib/route"
import type { Fetch, TokenStorage } from "@/store/shell"

export const CONNECT_PATH = "/api/connect"
export const CONNECT_DISABLE_PATH = `${CONNECT_PATH}/disable`
export const CONNECT_ROTATE_PATH = `${CONNECT_PATH}/rotate`
export const SUSPENDED_LABEL = "Suspended"
export const CONTACT_LABEL = "Contact"
export const APPEAL = "to appeal"
export const SUSPENDED_CONNECT = "Connect is off and this address no longer works. Run caudra connect forget before enabling it again."
export const CAP_NOTICE = "New client networks are refused until"
export const KNOWN_NETWORKS = "Networks already seen keep working."
export const LABEL_PENDING = "Waiting for the relay to accept a new address. The relay limits how often a server changes its address, and this server tries again later."
export const LABEL_PENDING_STATUS = "Waiting for address"
export const ROTATE_CONNECT = "Rotating gives this server a new secret address. The current address stops working once the relay accepts the new one. Its bookmarks and QR codes stop working, and browsers sign in again at the new address. Linked nodes get the new address automatically while they are linked, including nodes that reach this server only through connect."
export const ROTATE_HERE = "This page uses the current address, so this browser then opens the new address and signs in there."
export const ROTATION_PENDING_HERE = "This browser uses the current address. Once the relay accepts the new one, this browser can no longer reach this server here. To sign in again, open a sign-in link from another signed-in device or from caudra serve pair."
export const ROTATED_AWAY = "This browser can no longer reach this server at its old address. To sign in again, open a sign-in link from another signed-in device or from caudra serve pair."
export const MAYBE_ROTATED_AWAY = "The rotation failed and this server no longer answers here, so it may have moved to a new address that this browser cannot reach. To sign in again, open a sign-in link from another signed-in device or from caudra serve pair."
export const ROTATION_PENDING_LABEL = "Address rotation pending:"
export const ROTATE_LABEL = "Rotate address"
export const ROTATING_LABEL = "Rotating…"
export const FOREIGN_CERTIFICATE = "Warning: a logged certificate for this device's name has a key this device never made. This device did not order it."
export const TRUST_MODEL_URL = "https://caudra.ai/docs/connect/#trust-model"
export const TRUST_MODEL_LABEL = "What this means"
export const LOG_ENTRY_LABEL = "Log entry"
export const TRANSPARENCY_CHECKED = "Certificate Transparency: checked at"
export const TRANSPARENCY_UNKNOWN = "Certificate Transparency: unknown. The last check failed:"
export const LAST_CHECK = "The last full check succeeded at"
export const FLOODED_LOG = "Warning: someone may be flooding the log for this device's name."
export const MORE_FOREIGN = "more foreign certificates that expire sooner are not listed."
export const TUNNEL_TRANSPORTS = { quic: "QUIC", websocket: "WebSocket" } as const
export const HTTP3_STATES = {
  on: "on",
  off_by_config: "off: [connect] http3 is false",
  relay_without_udp: "off: the relay takes no QUIC",
  endpoint_down: "off: the QUIC endpoint did not start",
} as const
export const DIRECT_OFF = "Off"
export const DIRECT_WAITING = "Waiting for the relay"
export const DIRECT_NONE = "No address found"
export const DIRECT_MISSING = {
  tunnel_not_quic: "No public address, because the tunnel runs over a WebSocket and the relay sees no UDP address for this server.",
  relay_unreported: "No public address, because the relay did not report one. The relay may need an update.",
  no_ipv6: "No IPv6 address, because this machine has no global IPv6 address.",
} as const
const directMissingSchema = z.enum(["tunnel_not_quic", "relay_unreported", "no_ipv6"])
/** How a client reaches a direct candidate: past the relay over the
 * internet, or on the server's tailnet or local network. */
const candidateViaSchema = z.union([directViaSchema, z.enum(["tailscale", "lan"])])
const CANDIDATE_VIA: Record<z.infer<typeof candidateViaSchema>, string> = { ...DIRECT_VIA, tailscale: ROUTE_PATHS.tailscale, lan: ROUTE_PATHS.lan }
export const locationChoiceSchema = z.enum(["auto", "eu", "us"])
export type LocationChoice = z.infer<typeof locationChoiceSchema>
export const connectChangeSchema = z.object({ location: locationChoiceSchema.optional(), expected_device_id: z.string().nullable().optional() })

export const connectStatusSchema = z.object({
  state: z.enum(["unavailable", "off", "registering", "connecting", "online"]),
  hosted: z.boolean(),
  device_id: z.string().nullable(),
  device_location: z.string().nullable(),
  move_required: z.boolean(),
  relay: z.string().nullable(),
  location: z.object({ id: z.string(), name: z.string() }).nullable(),
  location_auto: z.boolean(),
  host: z.string().nullable(),
  /** The registered device's name, without its label. */
  device_host: z.string().nullable().default(null),
  certificate_valid_until: z.number().int().nonnegative().nullable(),
  tunnel_error: z.string().nullable(),
  certificate_error: z.string().nullable(),
  suspended: z.object({
    reason: z.string(),
    reason_label: z.string(),
    contact: z.string(),
    message: z.string(),
    time: z.number().int().nonnegative(),
  }).nullable().default(null),
  client_networks_capped_until: z.number().int().nonnegative().nullable().default(null),
  label_pending: z.boolean().default(false),
  rotation_pending: z.string().nullable().default(null),
  rotation_refused: z.string().nullable().default(null),
  /** What carries the tunnel while it is online. */
  tunnel_transport: z.enum(["quic", "websocket"]).nullable().default(null),
  /** Whether browsers reach the server over HTTP/3 while the tunnel is
   * online, or why not. */
  http3: z.enum(["on", "off_by_config", "relay_without_udp", "endpoint_down"]).nullable().default(null),
  /** Whether `[connect] direct` is on. */
  direct: z.boolean().default(false),
  /** Where clients reach the server past the relay while the tunnel is
   * online over QUIC. */
  direct_candidates: z.array(z.object({ address: z.string(), via: candidateViaSchema })).default([]),
  /** Why no public address of a kind is among `direct_candidates`, while
   * direct is on and the tunnel online. */
  direct_missing: z.array(directMissingSchema).default([]),
  /** How many linked nodes and signed-in devices reach the server directly
   * and through the relay, in a status read while direct is on and the
   * tunnel online. */
  peers: z.object({ direct: z.number().int().nonnegative(), relayed: z.number().int().nonnegative() }).nullable().default(null),
  transparency: z.object({
    checked_at: z.number().int().nonnegative().nullable(),
    error: z.string().nullable(),
    /** How many entries the log lists for the device's names, when that is
     * more than one check reads. */
    overflow: z.number().int().nonnegative().nullable().default(null),
    foreign: z.array(z.object({
      serial: z.string(),
      issuer: z.string(),
      not_before: z.number().int().nonnegative(),
      not_after: z.number().int().nonnegative(),
      link: z.string(),
    })),
    /** How many more foreign certificates the watch found, each expiring no
     * later than any in `foreign`. */
    omitted: z.number().int().nonnegative().default(0),
  }).default({ checked_at: null, error: null, overflow: null, foreign: [], omitted: 0 }),
  /** The addresses this server kept at the hosted locations it moved away
   * from, which it returns to when it moves back. */
  kept: z.array(z.object({ location: z.string(), host: z.string() })).default([]),
  /** Only in a rotation's answer to a browser that asked through the old
   * address: a one-time link that signs it in at the new one. */
  sign_in_url: z.string().optional(),
})

export type ConnectStatus = z.infer<typeof connectStatusSchema>
/** What carries the tunnel and whether HTTP/3 is on, while it is online. */
export function transportLine(status: ConnectStatus): string | null {
  if (!status.tunnel_transport || !status.http3) return null
  return `Tunnel: ${TUNNEL_TRANSPORTS[status.tunnel_transport]}. HTTP/3: ${HTTP3_STATES[status.http3]}.`
}

/** Where clients reach the server past the relay, or why nowhere. */
export function directAddresses(status: ConnectStatus): string {
  if (!status.direct) return DIRECT_OFF
  if (status.direct_candidates.length === 0) return status.direct_missing.length === 0 ? DIRECT_WAITING : DIRECT_NONE
  return status.direct_candidates.map(({ address, via }) => `${address} (${CANDIDATE_VIA[via]})`).join(", ")
}

/** How many peers reach the server directly and through the relay, such as "1 direct, 2 through the relay". */
export function peersText(peers: NonNullable<ConnectStatus["peers"]>): string {
  return `${peers.direct} direct, ${peers.relayed} through the relay`
}

export type ConnectAction = "enable" | "disable" | "forget" | "rotate"

/** The refusal reason that says the device moved since the change was confirmed. */
export const MOVED_REFUSAL = "stale"
const refusalSchema = z.object({ reason: z.string() })

/** Whether `error` is the server refusing a change because the device moved
 * since it was confirmed, rather than for another reason such as being busy. */
export function movedSinceConfirmation(error: unknown): boolean {
  return error instanceof Refused && refusalSchema.safeParse(error.details).data?.reason === MOVED_REFUSAL
}

export function connectApi(fetch: Fetch, storage: TokenStorage) {
  const send = signedIn(fetch, storage)
  async function call(path: string, method: string, location?: LocationChoice, expected_device_id?: string | null) {
    const body = method === "POST" && path === CONNECT_PATH ? JSON.stringify(connectChangeSchema.parse({ location, expected_device_id })) : undefined
    return connectStatusSchema.parse(await (await send(path, { method, body, ...(body ? { headers: { "Content-Type": "application/json" } } : {}) })).json())
  }
  return {
    status: () => call(CONNECT_PATH, "GET"),
    change: (action: ConnectAction, location?: LocationChoice, expectedDeviceId?: string | null) => call(
      action === "disable" ? CONNECT_DISABLE_PATH : action === "rotate" ? CONNECT_ROTATE_PATH : CONNECT_PATH,
      action === "forget" ? "DELETE" : "POST",
      location, expectedDeviceId
    ),
  }
}
