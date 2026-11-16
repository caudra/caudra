import type { StateCreator } from "zustand/vanilla"

import { connectApi, type ConnectAction, type ConnectStatus, type LocationChoice } from "@/connect/api"
import type { AppState } from "@/store"
import { Refused } from "@/lib/api"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

export interface ConnectState {
  connectStatus: ConnectStatus | null
  connectError: string | null
  connectBusy: ConnectAction | null
  refreshConnect: () => Promise<void>
  changeConnect: (action: ConnectAction, location?: LocationChoice, expectedDeviceId?: string | null) => Promise<ConnectStatus | undefined>
}

export function createConnectSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], ConnectState> {
  return (set, get) => {
    const api = connectApi(fetch, storage)
    let revision = 0
    return {
      connectStatus: null,
      connectError: null,
      connectBusy: null,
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
        set({ connectBusy: action, connectError: null })
        try {
          set({ connectStatus: await api.change(action, location, expectedDeviceId) })
        } catch (error) {
          set({ connectError: failureText(error, get().refresh) })
          if (action === "enable" && error instanceof Refused && error.status === 409) {
            try {
              const connectStatus = await api.status()
              set({ connectStatus })
              if (!connectStatus.suspended) return connectStatus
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
