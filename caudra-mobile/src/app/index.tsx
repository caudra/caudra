import { useEffect, useState } from "react"
import { ActivityIndicator, FlatList, RefreshControl, Text, View } from "react-native"
import { Redirect, Stack } from "expo-router"
import { useStore } from "zustand"

import { shownOrder } from "@/sessions/organization"
import { useOrganized } from "@/sessions/use-organized"
import { useApp } from "@/store"
import { PAIR_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { ConnectionNote } from "~/servers/connection-note"
import { ServerBar } from "~/servers/server-bar"
import { useServers } from "~/servers/provider"
import { SessionRow } from "~/sessions/session-row"

const NO_SESSIONS = "No sessions yet. Start one in Caudra on the computer."

function Sessions({ connection }: { connection: ServerConnection }) {
  const online = useApp((state) => state.connection === "online")
  const unlisted = useApp((state) => state.listed === null)
  const listError = useApp((state) => state.listError)
  const refreshSessions = useApp((state) => state.refreshSessions)
  const rows = shownOrder(useOrganized())
  const [refreshing, setRefreshing] = useState(false)

  useEffect(() => {
    if (online && unlisted) void refreshSessions()
  }, [online, unlisted, refreshSessions])

  async function refresh() {
    setRefreshing(true)
    try {
      await (online ? refreshSessions() : connection.wake())
    } finally {
      setRefreshing(false)
    }
  }

  return (
    <FlatList
      testID="sessions"
      data={rows}
      keyExtractor={(row) => row.id}
      renderItem={({ item }) => <SessionRow session={item} />}
      refreshControl={<RefreshControl refreshing={refreshing} onRefresh={() => void refresh()} />}
      ListHeaderComponent={listError === null ? undefined : <Text className="px-4 py-2 text-sm text-destructive">{listError}</Text>}
      ListEmptyComponent={
        unlisted ? <ActivityIndicator className="p-8" /> : <Text className="p-8 text-center text-muted-foreground">{NO_SESSIONS}</Text>
      }
    />
  )
}

export default function Home() {
  const { registry, active } = useServers()
  const name = useStore(registry.state, (state) => state.servers.find((server) => server.id === active?.id)?.name)
  if (active === null) return <Redirect href={PAIR_ROUTE} />
  return (
    <View className="flex-1 bg-background">
      <Stack.Screen options={{ title: name }} />
      <ServerBar />
      <ConnectionNote connection={active} />
      <Sessions connection={active} />
    </View>
  )
}
