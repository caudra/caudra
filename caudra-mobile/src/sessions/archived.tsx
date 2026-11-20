import { useEffect } from "react"
import { ActivityIndicator, Alert, FlatList, Pressable, RefreshControl, Text, View } from "react-native"
import { router } from "expo-router"

import { errorMessage } from "@/lib/error-message"
import { nodeOf } from "@/lib/node"
import { sessionLabel, type ListedSession } from "@/sessions/api"
import { deleteEffect, deleteTitle } from "@/sessions/delete"
import { useApp } from "@/store"
import { chatHref } from "~/navigation/routes"
import { placeLine } from "~/sessions/session-row"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const NO_ARCHIVED = "No archived sessions."
export const RETRY_ARCHIVED = "Retry archived sessions"
export const UNARCHIVE = "Unarchive"
export const SESSION_RESTORED = "Session restored"
export const DELETE = "Delete"
const CANCEL = "Cancel"
const ERROR_TITLE = "Error"

function failed(error: unknown) {
  Alert.alert(ERROR_TITLE, errorMessage(error))
}

function Action({ testID, label, icon, destructive = false, disabled, onPress }: { testID: string; label: string; icon: typeof icons.archive; destructive?: boolean; disabled: boolean; onPress: () => void }) {
  const tone = destructive ? "text-destructive" : "text-foreground"
  return (
    <Pressable testID={testID} accessibilityRole="button" accessibilityLabel={label} accessibilityState={{ disabled }} disabled={disabled} onPress={onPress} className={`min-h-11 flex-row items-center gap-1.5 rounded-md border border-border px-3 ${disabled ? "opacity-50" : ""}`}>
      <Icon icon={icon} size="sm" className={tone} />
      <Text className={`text-sm ${tone}`}>{label}</Text>
    </Pressable>
  )
}

function ArchivedRow({ session }: { session: ListedSession }) {
  const title = sessionLabel(session, useApp((state) => state.sessions[session.id]?.title))
  const place = useApp((state) => placeLine(state, session))
  const busy = useApp((state) => state.sessionActionBusy)
  const changeSession = useApp((state) => state.changeSession)
  const deleteSessions = useApp((state) => state.deleteSessions)

  function confirmDelete() {
    Alert.alert(deleteTitle(1, title), deleteEffect(1), [
      { text: CANCEL, style: "cancel" },
      { text: DELETE, style: "destructive", onPress: () => void deleteSessions([session]).catch(failed) },
    ])
  }

  return (
    <View testID={`archived-${session.id}`} className="gap-2 border-b border-border px-4 py-3">
      <Pressable accessibilityRole="button" onPress={() => router.push(chatHref(nodeOf(session), session.id))} className="gap-1">
        <Text numberOfLines={1} className="text-base text-foreground">{title}</Text>
        <Text numberOfLines={1} className="text-xs text-muted-foreground">{place}</Text>
      </Pressable>
      <View className="flex-row gap-2">
        <Action testID={`unarchive-${session.id}`} label={UNARCHIVE} icon={icons.unarchive} disabled={busy} onPress={() => void changeSession(session, { archived: false }, SESSION_RESTORED).catch(failed)} />
        <Action testID={`delete-${session.id}`} label={DELETE} icon={icons.delete} destructive disabled={busy} onPress={confirmDelete} />
      </View>
    </View>
  )
}

/** The server's archived sessions, newest first, a page at a time, each to unarchive or delete. */
export function ArchivedSessions() {
  const rows = useApp((state) => state.archived)
  const loading = useApp((state) => state.archiveLoading)
  const error = useApp((state) => state.archiveError)
  const more = useApp((state) => state.archivedCursor !== null)
  const show = useApp((state) => state.showArchived)

  useEffect(() => {
    if (rows === null && !loading && !error) void show()
  }, [rows, loading, error, show])

  return (
    <View className="flex-1 bg-background">
      <FlatList
        testID="archived-sessions"
        data={rows ?? []}
        keyExtractor={(row) => row.id}
        renderItem={({ item }) => <ArchivedRow session={item} />}
        refreshControl={<RefreshControl refreshing={false} onRefresh={() => void show()} />}
        onEndReached={() => {
          if (more && !loading) void show(true)
        }}
        ListHeaderComponent={error ? (
          <View className="gap-2 p-4">
            <Text accessibilityRole="alert" className="text-sm text-destructive">{error}</Text>
            <Pressable accessibilityRole="button" onPress={() => void show()} className="min-h-11 justify-center self-start rounded-md border border-border px-4">
              <Text className="text-foreground">{RETRY_ARCHIVED}</Text>
            </Pressable>
          </View>
        ) : undefined}
        ListEmptyComponent={rows?.length === 0 ? <Text className="p-8 text-center text-muted-foreground">{NO_ARCHIVED}</Text> : undefined}
        ListFooterComponent={loading ? <ActivityIndicator className="p-4" /> : undefined}
      />
    </View>
  )
}
