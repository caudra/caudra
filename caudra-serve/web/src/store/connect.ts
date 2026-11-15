import type { StateCreator } from "zustand/vanilla"

import { connectApi, type ConnectAction, type ConnectStatus } from "@/connect/api"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

export interface ConnectState {
  connectStatus: ConnectStatus | null
  connectError: string | null
  connectBusy: ConnectAction | null
  refreshConnect: () => Promise<void>
  changeConnect: (action: ConnectAction) => Promise<void>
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
      changeConnect: async (action) => {
        if (get().connectBusy) return
        revision++
        set({ connectBusy: action, connectError: null })
        try {
          set({ connectStatus: await api.change(action) })
        } catch (error) {
          set({ connectError: failureText(error, get().refresh) })
        } finally {
          set({ connectBusy: null })
        }
      },
    }
  }
}
