import { Pressable, ScrollView, Text, View } from "react-native"
import { router } from "expo-router"
import { useStore } from "zustand"

import { PAIR_ROUTE, SETTINGS_ROUTE } from "~/navigation/routes"
import { useServers } from "~/servers/provider"
import { confirmSignOut, SIGN_OUT } from "~/servers/sign-out"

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
              className={`rounded-md border px-3 py-1 ${server.id === active?.id ? "border-primary bg-primary" : "border-border"}`}
            >
              <Text className={server.id === active?.id ? "text-primary-foreground" : "text-foreground"}>{server.name}</Text>
            </Pressable>
          ))}
        </ScrollView>
      )}
      <View className="flex-row gap-4">
        <Pressable testID="settings" onPress={() => router.push(SETTINGS_ROUTE)}>
          <Text className="text-primary">{SETTINGS}</Text>
        </Pressable>
        <Pressable testID="add-server" onPress={() => router.push(PAIR_ROUTE)}>
          <Text className="text-primary">{ADD_SERVER}</Text>
        </Pressable>
        <Pressable testID="sign-out" onPress={() => shown && confirmSignOut(shown.name, signOut)}>
          <Text className="text-destructive">{SIGN_OUT}</Text>
        </Pressable>
      </View>
    </View>
  )
}
