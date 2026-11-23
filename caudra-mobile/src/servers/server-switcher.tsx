import { useState } from "react"
import { Pressable, Text, type ColorValue } from "react-native"
import { router } from "expo-router"
import { useStore } from "zustand"

import { PAIR_ROUTE } from "~/navigation/routes"
import { useServers } from "~/servers/provider"
import { serverName } from "~/servers/server-name"
import { ActionMenu } from "~/ui/action-menu"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const SWITCH_SERVER = "Switch server"
export const ADD_SERVER = "Add server"
export const SHOWN_SERVER = "Shown now"

/** The home's title: the server shown, which opens the paired servers to
 * switch between, after the way to add one, which no list of them pushes
 * out of reach. Drawn in the header's `tint`. */
export function ServerSwitcher({ tint }: { tint: ColorValue | undefined }) {
  const { registry, active, show } = useServers()
  const servers = useStore(registry.state, (state) => state.servers)
  const shown = servers.find((server) => server.id === active?.id)
  const [choosing, setChoosing] = useState(false)
  const color = typeof tint === "string" ? tint : undefined
  return <>
    <Pressable
      testID="server-switcher"
      accessibilityRole="button"
      accessibilityLabel={shown ? `${SWITCH_SERVER}: ${serverName(shown)}` : SWITCH_SERVER}
      onPress={() => setChoosing(true)}
      className="min-h-11 shrink flex-row items-center gap-1 px-1"
    >
      <Text numberOfLines={1} style={{ color }} className="shrink text-lg font-semibold">{shown && serverName(shown)}</Text>
      <Icon icon={icons.down} size="sm" tint={color} />
    </Pressable>
    {choosing && <ActionMenu title={SWITCH_SERVER} visible testID="server-menu" onClose={() => setChoosing(false)} actions={[
      { testID: "add-server", icon: icons.add, title: ADD_SERVER, onPress: () => router.push(PAIR_ROUTE) },
      ...servers.map((server) => ({
        testID: `server-${server.id}`,
        icon: icons.server,
        title: serverName(server),
        meta: server.id === active?.id ? SHOWN_SERVER : undefined,
        onPress: () => show(server.id),
      })),
    ]} />}
  </>
}
