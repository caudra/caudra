import { z } from "zod"

import { pairInterfaceSchema } from "@/lib/pair-interface"
import { qrSchema } from "@/lib/qr"
import type { Route } from "@/lib/route"
import { DEVICE_TOKEN, refusalOf, type Fetch, type TokenStorage } from "@/store/shell"

export const DEVICES_PATH = "/api/devices"
export const DEVICE_INVITATIONS_PATH = "/api/devices/invitations"
const NOT_FOUND = 404
/** The server signed the browser out but could not save that: it removed
 * its list of browsers instead, or could not remove that either. */
export const INTERNAL_SERVER_ERROR = 500
export const INSUFFICIENT_STORAGE = 507
const SIGN_OUT_NOT_SAVED = [INTERNAL_SERVER_ERROR, INSUFFICIENT_STORAGE]

/** What a restart of the server does to a sign-out it could not save: with
 * its list of browsers removed, it signs every browser out; with the list
 * kept, it signs that browser back in. */
export type NotSaved = "file_removed" | "file_kept"

/** A browser signed in to the server, as the Devices panel lists it. */
export interface Device {
  id: string
  label: string
  created_at: string
  /** Kept to the hour, so a busy page writes nothing on each request. */
  last_seen: string
  expires_at: string
  /** The browser that asked for the list. */
  current: boolean
  /** Signed out, but the server could not save that yet, or null. Signing
   * it out again retries the save. */
  unsaved_sign_out: NotSaved | null
  /** The host of the push service that wakes this device, or null. */
  push: string | null
  /** The ways the device holds a socket or event stream open now, best
   * first; empty while it holds none, absent from a hub too old to say. */
  routes?: Route[]
  /** How its latest request since the server started came, or null. */
  last_route?: Route | null
}

export const devicePairingSchema = z.object({
  /** A link at each address the server answers at, the likeliest first and
   * loopback last, all with the same single-use code. */
  links: z.array(pairInterfaceSchema.extend({ url: z.string(), qr: qrSchema })).min(1),
  /** UTC milliseconds. */
  expires_at: z.number().int().nonnegative(),
  /** Why no other device reaches the server, and how to rebind it, when
   * every link is on loopback. */
  advice: z.string().optional(),
  connect_waiting: z.string().optional(),
  /** What to ask what became of the code, absent from a server too old to
   * say. */
  pairing: z.string().optional(),
})

export type DevicePairing = z.infer<typeof devicePairingSchema>

/** What became of a sign-in code: still waiting, used by a device, run out,
 * or spent by signing out every device. */
export const pairingOutcomeSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("pending") }),
  z.object({ state: z.literal("signed_in"), label: z.string(), address: z.string() }),
  z.object({ state: z.literal("expired") }),
  z.object({ state: z.literal("cancelled") }),
])

export type PairingOutcome = z.infer<typeof pairingOutcomeSchema>

/** A sign-out the server could not save, and why. */
export class SignOutNotSaved extends Error {}

export interface DevicesApi {
  /** The sign-outs not saved first, then newest use first. */
  list: () => Promise<Device[]>
  signOut: (id: string) => Promise<void>
  signOutAll: () => Promise<void>
  /** Mints a sign-in code for another device. */
  pair: () => Promise<DevicePairing>
  /** What became of the code `pairing` names, after waiting a while for it
   * to settle, or null once the server no longer knows it. */
  watch: (pairing: string, signal: AbortSignal) => Promise<PairingOutcome | null>
}

export function devicePath(id: string): string {
  return `${DEVICES_PATH}/${encodeURIComponent(id)}`
}

export function invitationPath(pairing: string): string {
  return `${DEVICE_INVITATIONS_PATH}/${encodeURIComponent(pairing)}`
}

/** The device routes, as the signed-in browser. */
export function devicesApi(fetch: Fetch, storage: TokenStorage): DevicesApi {
  function send(path: string, method: string, signal?: AbortSignal): Promise<Response> {
    const token = storage.getItem(DEVICE_TOKEN)
    return fetch(path, {
      method,
      headers: token ? { Authorization: `Bearer ${token}` } : {},
      signal,
    })
  }
  async function call(path: string, method: string): Promise<Response> {
    const response = await send(path, method)
    if (method === "DELETE" && SIGN_OUT_NOT_SAVED.includes(response.status)) {
      throw new SignOutNotSaved(await response.text())
    }
    if (!response.ok) {
      throw await refusalOf(response)
    }
    return response
  }
  return {
    list: async () => (await (await call(DEVICES_PATH, "GET")).json()) as Device[],
    signOut: async (id) => {
      await call(devicePath(id), "DELETE")
    },
    signOutAll: async () => {
      await call(DEVICES_PATH, "DELETE")
    },
    pair: async () => devicePairingSchema.parse(await (await call(DEVICE_INVITATIONS_PATH, "POST")).json()),
    watch: async (pairing, signal) => {
      const response = await send(invitationPath(pairing), "GET", signal)
      if (response.status === NOT_FOUND) return null
      if (!response.ok) throw await refusalOf(response)
      return pairingOutcomeSchema.parse(await response.json())
    },
  }
}
