import { useStore } from "zustand"

import { THIS_SERVER } from "@/store"
import { useServers } from "~/servers/provider"
import { serverName } from "~/servers/server-name"

/** What the app calls the server shown. */
export function useServerName(): string {
  const { registry, active } = useServers()
  return useStore(registry.state, (state) => {
    const shown = state.servers.find((server) => server.id === active?.id)
    return shown === undefined ? THIS_SERVER : serverName(shown)
  })
}
