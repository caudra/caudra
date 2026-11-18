import { useState, type ReactNode } from "react"
import { Redirect } from "expo-router"

import { HOME_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { useServers } from "~/servers/provider"

/** A screen of the server shown when it opened. Once another server shows, it leaves for home instead of showing that server's store. */
export function ServerScreen({ children }: { children: (connection: ServerConnection) => ReactNode }) {
  const { active } = useServers()
  const [opened] = useState(active)
  if (opened === null || opened !== active) return <Redirect href={HOME_ROUTE} />
  return children(opened)
}
