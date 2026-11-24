import { useEffect, useState } from "react"
import { ActivityIndicator, Alert, FlatList, RefreshControl, View } from "react-native"
import { router } from "expo-router"

import { errorMessage } from "@/lib/error-message"
import { nodeOf } from "@/lib/node"
import { sessionLabel, type ListedSession } from "@/sessions/api"
import { deleteEffect, deleteTitle } from "@/sessions/delete"
import { useApp } from "@/store"
import { useServerName } from "~/servers/use-server-name"
import { chatHref } from "~/navigation/routes"
import { placeLine } from "~/sessions/session-row"
import { ActionMenu } from "~/ui/action-menu"
import { Button } from "~/ui/button"
import { confirmAction } from "~/ui/confirm-action"
import { EmptyState } from "~/ui/empty-state"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"
import { MotionView, ROW_MOTION } from "~/ui/motion"
import { useBottomInset } from "~/ui/bottom-inset"

export const NO_ARCHIVED = "No archived sessions."
export const RETRY_ARCHIVED = "Retry archived sessions"
export const UNARCHIVE = "Unarchive"
export const SESSION_RESTORED = "Session restored"
export const DELETE = "Delete"
const ERROR_TITLE = "Error"
const MORE_FOR = "More for"

function failed(error: unknown) {
  Alert.alert(ERROR_TITLE, errorMessage(error))
}

function ArchivedRow({ session }: { session: ListedSession }) {
  const title = sessionLabel(session, useApp((state) => state.sessions[session.id]?.title))
  const serverName = useServerName()
  const place = useApp((state) => placeLine(state, session, serverName))
  const busy = useApp((state) => state.sessionActionBusy)
  const changeSession = useApp((state) => state.changeSession)
  const deleteSessions = useApp((state) => state.deleteSessions)
  const [menu, setMenu] = useState(false)

  function confirmDelete() {
    confirmAction(deleteTitle(1, title), deleteEffect(1), DELETE, () => void deleteSessions([session]).catch(failed))
  }

  return (
    <MotionView {...ROW_MOTION} testID={`archived-${session.id}`} className="border-b border-border px-3 py-1">
      <ListRow icon={icons.archive} title={title} meta={place} onPress={() => router.push(chatHref(nodeOf(session), session.id))}
        aside={<Button testID={`unarchive-${session.id}`} icon={icons.unarchive} label={UNARCHIVE} disabled={busy}
          onPress={() => void changeSession(session, { archived: false }, SESSION_RESTORED).catch(failed)} />}
        menu={{ testID: `archived-more-${session.id}`, label: `${MORE_FOR} ${title}`, onPress: () => setMenu(true) }} />
      {menu && <ActionMenu title={title} visible testID={`archived-menu-${session.id}`} onClose={() => setMenu(false)}
        actions={[{ testID: `delete-${session.id}`, icon: icons.delete, title: DELETE, disabled: busy, onPress: confirmDelete }]} />}
    </MotionView>
  )
}

/** The server's archived sessions, newest first, a page at a time, each to unarchive or delete. */
export function ArchivedSessions() {
  const bottomInset = useBottomInset()
  const rows = useApp((state) => state.archived)
  const loading = useApp((state) => state.archiveLoading)
  const error = useApp((state) => state.archiveError)
  const more = useApp((state) => state.archivedCursor !== null)
  const show = useApp((state) => state.showArchived)

  const [pulling, setPulling] = useState(false)

  useEffect(() => {
    if (rows === null && !loading && !error) void show()
  }, [rows, loading, error, show])

  async function pull() {
    setPulling(true)
    try {
      await show()
    } finally {
      setPulling(false)
    }
  }

  return (
    <View className="flex-1 bg-background">
      <FlatList
        testID="archived-sessions"
        contentContainerStyle={bottomInset}
        data={rows ?? []}
        keyExtractor={(row) => row.id}
        renderItem={({ item }) => <ArchivedRow session={item} />}
        refreshControl={<RefreshControl refreshing={pulling} onRefresh={() => void pull()} />}
        onEndReached={() => {
          if (more && !loading) void show(true)
        }}
        ListHeaderComponent={error ? (
          <Notice tone="danger" text={error} className={SCREEN_NOTICE}
            action={<Button icon={icons.retry} label={RETRY_ARCHIVED} onPress={() => void show()} />} />
        ) : undefined}
        ListEmptyComponent={rows?.length === 0 ? <EmptyState testID="archived-none" icon={icons.archive} text={NO_ARCHIVED} /> : undefined}
        ListFooterComponent={loading && !pulling ? <ActivityIndicator className="p-4" /> : undefined}
      />
    </View>
  )
}
