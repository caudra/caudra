import type { StateCreator } from "zustand/vanilla"

import type { ServerAddress } from "@/acp/socket"
import { connectApi, movedSinceConfirmation, type ConnectAction, type ConnectStatus, type LocationChoice } from "@/connect/api"
import type { AppState } from "@/store"
import { Refused } from "@/lib/api"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

const HTTPS = "https:"

/** Where the page is, and how it opens another address. */
export interface PageLocation extends ServerAddress {
  assign: (url: string) => void
}

export type ConnectMove = "moved" | "maybe"

export interface ConnectState {
  connectStatus: ConnectStatus | null
  connectError: string | null
  connectBusy: ConnectAction | null
  /** The host this page is at. */
  connectPageHost: string
  /** Whether a rotation this page started at the old address finished
   * without a sign-in link for the new one, or failed with the server out of
   * reach after, so it may have. */
  connectMovedAway: ConnectMove | null
  refreshConnect: () => Promise<void>
  changeConnect: (action: ConnectAction, location?: LocationChoice, expectedDeviceId?: string | null) => Promise<ConnectStatus | undefined>
}

/** Whether `url`, the sign-in link a rotation answered with, opens `host`,
 * the new address, over HTTPS. */
function opensNewAddress(url: string, host: string | null): boolean {
  if (!URL.canParse(url)) return false
  const target = new URL(url)
  return target.protocol === HTTPS && target.host === host
}

export function createConnectSlice(fetch: Fetch, storage: TokenStorage, page: PageLocation): StateCreator<AppState, [], [], ConnectState> {
  return (set, get) => {
    const api = connectApi(fetch, storage)
    let revision = 0
    const reread = async (answered: boolean) => {
      try {
        set({ connectStatus: await api.status() })
      } catch {
        // The failure that led here stays shown.
        if (!answered) {
          set({ connectMovedAway: "maybe" })
          return
        }
      }
      const status = get().connectStatus
      set({ connectMovedAway: status !== null && !status.rotation_pending && status.host !== page.host ? "moved" : null })
    }
    return {
      connectStatus: null,
      connectError: null,
      connectBusy: null,
      connectPageHost: page.host,
      connectMovedAway: null,
      refreshConnect: async () => {
        if (get().connectBusy) return
        const attempt = ++revision
        try {
          const connectStatus = await api.status()
          if (attempt === revision) set({ connectStatus, connectError: null })
        } catch (error) {
          if (attempt === revision) set({ connectError: failureText(error, get().refresh) })
        }
      },
      changeConnect: async (action, location, expectedDeviceId) => {
        if (get().connectBusy) return
        revision++
        const rotatingHere = action === "rotate" && get().connectStatus?.host === page.host
        set({ connectBusy: action, connectError: null, connectMovedAway: null })
        try {
          const { sign_in_url: signIn, ...connectStatus } = await api.change(action, location, expectedDeviceId)
          set({ connectStatus })
          if (action === "rotate" && signIn && opensNewAddress(signIn, connectStatus.host)) page.assign(signIn)
          else if (rotatingHere) await reread(true)
        } catch (error) {
          set({ connectError: failureText(error, get().refresh) })
          if (rotatingHere) await reread(false)
          if (action === "enable" && error instanceof Refused && error.status === 409) {
            try {
              const connectStatus = await api.status()
              set({ connectStatus })
              if (movedSinceConfirmation(error) && !connectStatus.suspended) return connectStatus
            } catch (refreshError) {
              set({ connectError: failureText(refreshError, get().refresh) })
            }
          }
        } finally {
          set({ connectBusy: null })
        }
      },
    }
  }
}
