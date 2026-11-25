import { useState } from "react"
import type { ColorValue } from "react-native"
import { router } from "expo-router"
import { useStore } from "zustand"

import { PAIR_ROUTE } from "~/navigation/routes"
import { useServers } from "~/servers/provider"
import { CONNECTION, routeSubtitle, useRouteSheet } from "~/servers/route-label"
import { serverName } from "~/servers/server-name"
import { ActionMenu } from "~/ui/action-menu"
import { HeaderTitleButton } from "~/ui/header-title-button"
import { icons } from "~/ui/icons"

export const SWITCH_SERVER = "Switch server"
export const ADD_SERVER = "Add server"
export const SHOWN_SERVER = "Shown now"

/** The home's title: the server shown, which opens the paired servers to
 * switch between, after the way to add one, which no list of them pushes
 * out of reach, and under it the route the phone reaches it by, which opens
 * the connection's details. Drawn in the header's `tint`. */
export function ServerSwitcher({ tint }: { tint: ColorValue | undefined }) {
  const { registry, active, show } = useServers()
  const servers = useStore(registry.state, (state) => state.servers)
  const shown = servers.find((server) => server.id === active?.id)
  const [choosing, setChoosing] = useState(false)
  const route = useRouteSheet(active)
  return <>
    <HeaderTitleButton testID="server-switcher" title={shown && serverName(shown)} label={SWITCH_SERVER} tint={tint} onPress={() => setChoosing(true)} subtitle={routeSubtitle(route)} />
    {choosing && <ActionMenu title={SWITCH_SERVER} visible testID="server-menu" onClose={() => setChoosing(false)} actions={[
      ...(route.title === null ? [] : [{ testID: "connection", icon: icons.route, title: CONNECTION, meta: route.title, onPress: route.open }]),
      { testID: "add-server", icon: icons.add, title: ADD_SERVER, onPress: () => router.push(PAIR_ROUTE) },
      ...servers.map((server) => ({
        testID: `server-${server.id}`,
        icon: icons.server,
        title: serverName(server),
        meta: server.id === active?.id ? SHOWN_SERVER : undefined,
        onPress: () => show(server.id),
      })),
    ]} />}
    {route.sheet}
  </>
}
