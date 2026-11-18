import { useEffect, useMemo, useState } from "react"
import { ActivityIndicator, FlatList, Pressable, RefreshControl, Text, View } from "react-native"
import { router } from "expo-router"

import { organize, shownOrder } from "@/sessions/organization"
import { useOrganized } from "@/sessions/use-organized"
import { useApp } from "@/store"
import { NEW_SESSION_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { SavedCopyNote } from "~/servers/saved-copy-note"
import { SessionRow } from "~/sessions/session-row"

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

/** The server's sessions, or until it lists them, the ones the app saved of it. */
export function SessionList({ connection }: { connection: Pick<ServerConnection, "wake"> }) {
  const online = useApp((state) => state.connection === "online")
  const unlisted = useApp((state) => state.listed === null)
  const listError = useApp((state) => state.listError)
  const refreshSessions = useApp((state) => state.refreshSessions)
  const saved = useApp((state) => (state.listed === null ? state.savedCopy : null))
  const live = shownOrder(useOrganized())
  const savedRows = useMemo(() => (saved === null ? null : shownOrder(organize(saved.listed, () => null))), [saved])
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
      data={savedRows ?? live}
      keyExtractor={(row) => row.id}
      renderItem={({ item }) => <SessionRow session={item} />}
      refreshControl={<RefreshControl refreshing={refreshing} onRefresh={() => void refresh()} />}
      ListHeaderComponent={
        <>
          {saved !== null && <SavedCopyNote savedAt={saved.savedAt} />}
          {listError !== null && <Text className="px-4 py-2 text-sm text-destructive">{listError}</Text>}
        </>
      }
      ListEmptyComponent={unlisted && saved === null ? <ActivityIndicator className="p-8" /> : <NoSessions />}
    />
  )
}
