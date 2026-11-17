import { z } from "zod"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const CONNECT_PATH = "/api/connect"
export const CONNECT_DISABLE_PATH = `${CONNECT_PATH}/disable`
export const SUSPENDED_LABEL = "Suspended"
export const CONTACT_LABEL = "Contact"
export const APPEAL = "to appeal"
export const SUSPENDED_CONNECT = "Connect is off and this address no longer works. Run caudra connect forget before enabling it again."
export const CAP_NOTICE = "New client networks are refused until"
export const KNOWN_NETWORKS = "Networks already seen keep working."
export const LABEL_PENDING = "Waiting for the relay to accept a new address. The relay limits how often a server changes its address, and this server tries again later."
export const LABEL_PENDING_STATUS = "Waiting for address"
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
})

export type ConnectStatus = z.infer<typeof connectStatusSchema>
export type ConnectAction = "enable" | "disable" | "forget"

export function connectApi(fetch: Fetch, storage: TokenStorage) {
  const send = signedIn(fetch, storage)
  async function call(path: string, method: string, location?: LocationChoice, expected_device_id?: string | null) {
    const body = method === "POST" && path === CONNECT_PATH ? JSON.stringify(connectChangeSchema.parse({ location, expected_device_id })) : undefined
    return connectStatusSchema.parse(await (await send(path, { method, body, ...(body ? { headers: { "Content-Type": "application/json" } } : {}) })).json())
  }
  return {
    status: () => call(CONNECT_PATH, "GET"),
    change: (action: ConnectAction, location?: LocationChoice, expectedDeviceId?: string | null) => call(
      action === "disable" ? CONNECT_DISABLE_PATH : CONNECT_PATH,
      action === "forget" ? "DELETE" : "POST",
      location, expectedDeviceId
    ),
  }
}
