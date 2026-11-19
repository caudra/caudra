import { View } from "react-native"
import { Redirect, router, Stack } from "expo-router"
import { useStore } from "zustand"

import { INBOX_ROUTE, NEW_SESSION_ROUTE, PAIR_ROUTE } from "~/navigation/routes"
import { ConnectionNote } from "~/servers/connection-note"
import { ServerBar } from "~/servers/server-bar"
import { useServers } from "~/servers/provider"
import { NEW_SESSION } from "~/sessions/new-session"
import { SessionList } from "~/sessions/session-list"
import { HeaderAction } from "~/workbench/header-action"

const INBOX = "Inbox"

export default function Home() {
  const { registry, active } = useServers()
  const name = useStore(registry.state, (state) => state.servers.find((server) => server.id === active?.id)?.name)
  if (active === null) return <Redirect href={PAIR_ROUTE} />
  return (
    <View className="flex-1 bg-background">
      <Stack.Screen
        options={{
          title: name,
          headerLeft: ({ tintColor }) => <HeaderAction testID="open-inbox" label={INBOX} tint={tintColor} onPress={() => router.push(INBOX_ROUTE)} />,
          headerRight: ({ tintColor }) => <HeaderAction testID="new-session" label={NEW_SESSION} tint={tintColor} onPress={() => router.push(NEW_SESSION_ROUTE)} />,
        }}
      />
      <ServerBar />
      <ConnectionNote connection={active} />
      <SessionList connection={active} />
    </View>
  )
}
