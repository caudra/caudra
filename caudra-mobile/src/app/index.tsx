import { useEffect, useState } from "react"
import { ActivityIndicator, FlatList, Pressable, RefreshControl, Text, View } from "react-native"
import { Redirect, router, Stack } from "expo-router"
import { useStore } from "zustand"

import { shownOrder } from "@/sessions/organization"
import { useOrganized } from "@/sessions/use-organized"
import { useApp } from "@/store"
import { NEW_SESSION_ROUTE, PAIR_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { ConnectionNote } from "~/servers/connection-note"
import { ServerBar } from "~/servers/server-bar"
import { useServers } from "~/servers/provider"
import { NEW_SESSION } from "~/sessions/new-session"
import { SessionRow } from "~/sessions/session-row"
import { HeaderAction } from "~/workbench/header-action"

const NO_SESSIONS = "No sessions yet."
const START_ONE = "Start a session"

function NoSessions() {
  return (
    <View className="items-center gap-4 p-8">
      <Text className="text-center text-muted-foreground">{NO_SESSIONS}</Text>
      <Pressable testID="start-first-session" accessibilityRole="button" onPress={() => router.push(NEW_SESSION_ROUTE)} className="rounded-md bg-primary px-4 py-3">
        <Text className="font-medium text-primary-foreground">{START_ONE}</Text>
      </Pressable>
    </View>
  )
}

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
        unlisted ? <ActivityIndicator className="p-8" /> : <NoSessions />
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
      <Stack.Screen
        options={{
          title: name,
          headerRight: ({ tintColor }) => <HeaderAction testID="new-session" label={NEW_SESSION} tint={tintColor} onPress={() => router.push(NEW_SESSION_ROUTE)} />,
        }}
      />
      <ServerBar />
      <ConnectionNote connection={active} />
      <Sessions connection={active} />
    </View>
  )
}
