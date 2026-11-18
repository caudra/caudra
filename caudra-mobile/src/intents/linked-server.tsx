import { useEffect, useState, type ReactNode } from "react"
import { Redirect } from "expo-router"
import { useStore } from "zustand"

import { HOME_ROUTE } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { useServers } from "~/servers/provider"

export const UNPAIRED_SERVER = "This link is for a server that is no longer paired."

/** Shows `children` once the paired server a link names is the one shown, switching to it once first.
 * A link naming no server opens on the server shown; one naming a server no longer paired opens nothing.
 * Once there, a later switch is the children's to handle, never undone here. */
export function LinkedServer({ server, children }: { server: string | undefined; children: ReactNode }) {
  const { registry, active } = useServers()
  const paired = useStore(registry.state, (state) => server === undefined || state.servers.some(({ id }) => id === server))
  const [arrived, setArrived] = useState(false)
  const here = arrived || server === undefined || active?.id === server
  const refused = !here && !paired

  useEffect(() => {
    if (here) setArrived(true)
    else if (paired && server !== undefined) registry.activate(server)
  }, [here, paired, server, registry])

  useEffect(() => {
    if (refused) nativeNotifier.message(UNPAIRED_SERVER)
  }, [refused])

  if (here) return children
  return refused ? <Redirect href={HOME_ROUTE} /> : null
}
