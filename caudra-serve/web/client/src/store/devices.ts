import type { StateCreator } from "zustand/vanilla"

import { devicesApi, SignOutNotSaved, type Device, type DevicePairing, type PairingOutcome } from "@/devices/api"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

export interface DevicesState {
  /** The browsers signed in to the server, once listed. */
  devices: Device[] | null
  devicesError: string | null
  refreshDevices: () => Promise<void>
  /** Signs out one browser, this one too: its next request gets 401 and
   * its sockets close. */
  signOutDevice: (id: string) => Promise<void>
  /** Signs out every browser, this one with them. */
  signOutEveryDevice: () => Promise<void>
  /** Links that sign in one more browser, once. */
  pairDevice: () => Promise<DevicePairing>
  /** What became of a code {@link pairDevice} minted, or null once the
   * server no longer knows it. */
  watchPairing: (pairing: string, signal: AbortSignal) => Promise<PairingOutcome | null>
}

export function createDevicesSlice(
  fetch: Fetch,
  storage: TokenStorage,
  beforeSignOut?: () => Promise<void>
): StateCreator<AppState, [], [], DevicesState> {
  return (set, get) => {
    const api = devicesApi(fetch, storage)
    const message = (error: unknown) => failureText(error, get().refresh)
    let listing = 0

    async function refreshDevices() {
      const attempt = ++listing
      try {
        const devices = await api.list()
        if (attempt === listing) {
          set({ devices, devicesError: null })
        }
      } catch (error) {
        if (attempt === listing) {
          set({ devicesError: message(error) })
        }
      }
    }

    /** A browser that signed itself out learns so from the server, as one
     * another browser signed out does. A sign-out the server took but could
     * not save signs this browser out all the same, and the list shows it to
     * every other browser to retry. */
    async function signOut(signOff: () => Promise<void>, signsOutThis: boolean) {
      // Subscription cleanup must never prevent device revocation.
      if (signsOutThis) await beforeSignOut?.().catch(() => undefined)
      try {
        await signOff()
      } catch (error) {
        if (!(error instanceof SignOutNotSaved)) {
          set({ devicesError: message(error) })
          return
        }
      }
      if (signsOutThis) {
        set({ devices: null, devicesError: null })
        await get().refresh()
      } else {
        await refreshDevices()
      }
    }

    return {
      devices: null,
      devicesError: null,
      refreshDevices,
      signOutDevice: (id) =>
        signOut(
          () => api.signOut(id),
          get().devices?.some((device) => device.id === id && device.current) ?? false
        ),
      signOutEveryDevice: () => signOut(api.signOutAll, true),
      pairDevice: () => api.pair(),
      watchPairing: (pairing, signal) => api.watch(pairing, signal),
    }
  }
}
