import { DEVICE_TOKEN, refusalOf, type Fetch, type TokenStorage } from "@/store/shell"

export const DEVICES_PATH = "/api/devices"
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
}

/** A sign-out the server could not save, and why. */
export class SignOutNotSaved extends Error {}

export interface DevicesApi {
  /** The sign-outs not saved first, then newest use first. */
  list: () => Promise<Device[]>
  signOut: (id: string) => Promise<void>
  signOutAll: () => Promise<void>
}

export function devicePath(id: string): string {
  return `${DEVICES_PATH}/${encodeURIComponent(id)}`
}

/** The device routes, as the signed-in browser. */
export function devicesApi(fetch: Fetch, storage: TokenStorage): DevicesApi {
  async function call(path: string, method: string): Promise<Response> {
    const token = storage.getItem(DEVICE_TOKEN)
    const response = await fetch(path, {
      method,
      headers: token ? { Authorization: `Bearer ${token}` } : {},
    })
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
  }
}
