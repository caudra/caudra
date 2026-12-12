import type { StateCreator } from "zustand/vanilla"

import { signedIn } from "@/lib/api"
import { fetchSetup, type ModelSetup } from "@/setup/api"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

export interface SetupState {
  modelSetup: ModelSetup | null
  refreshSetup: () => Promise<void>
}

export function createSetupSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], SetupState> {
  const send = signedIn(fetch, storage)
  let latest = 0
  return (set) => ({
    modelSetup: null,
    refreshSetup: async () => {
      const request = ++latest
      const modelSetup = await fetchSetup(send).catch(() => null)
      if (request === latest) set({ modelSetup })
    },
  })
}
