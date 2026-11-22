import { Pressable, ScrollView, Text, View } from "react-native"
import { router } from "expo-router"
import { useStore } from "zustand"

import { PAIR_ROUTE, SETTINGS_ROUTE } from "~/navigation/routes"
import { useServers } from "~/servers/provider"
import { RouteLabel } from "~/servers/route-label"
import { confirmSignOut, SIGN_OUT } from "~/servers/sign-out"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const SETTINGS = "Settings"
const ADD_SERVER = "Add server"

/** The paired servers to switch between, and the way to add one or sign out of the one shown. */
export function ServerBar() {
  const { registry, active, show, signOut } = useServers()
  const servers = useStore(registry.state, (state) => state.servers)
  const shown = servers.find((server) => server.id === active?.id)

  return (
    <View className="gap-2 border-b border-border px-4 py-2">
      {servers.length > 1 && (
        <ScrollView horizontal showsHorizontalScrollIndicator={false} contentContainerClassName="gap-2">
          {servers.map((server) => (
            <Pressable
              key={server.id}
              testID={`server-${server.id}`}
              onPress={() => show(server.id)}
              className={`flex-row items-center gap-1.5 rounded-md border px-3 py-1 ${server.id === active?.id ? "border-primary bg-primary" : "border-border"}`}
            >
              <Icon icon={icons.server} size="sm" className={server.id === active?.id ? "text-primary-foreground" : "text-foreground"} />
              <Text className={server.id === active?.id ? "text-primary-foreground" : "text-foreground"}>{server.name}</Text>
            </Pressable>
          ))}
        </ScrollView>
      )}
      <View className="flex-row items-center gap-4">
        <Pressable testID="settings" accessibilityRole="button" onPress={() => router.push(SETTINGS_ROUTE)} className="flex-row items-center gap-1.5">
          <Icon icon={icons.settings} size="sm" className="text-primary" />
          <Text className="text-primary">{SETTINGS}</Text>
        </Pressable>
        <Pressable testID="add-server" accessibilityRole="button" onPress={() => router.push(PAIR_ROUTE)} className="flex-row items-center gap-1.5">
          <Icon icon={icons.add} size="sm" className="text-primary" />
          <Text className="text-primary">{ADD_SERVER}</Text>
        </Pressable>
        <Pressable testID="sign-out" onPress={() => shown && confirmSignOut(shown.name, signOut)}>
          <Text className="text-destructive">{SIGN_OUT}</Text>
        </Pressable>
        {active && <View className="ml-auto"><RouteLabel connection={active} /></View>}
      </View>
    </View>
  )
}
