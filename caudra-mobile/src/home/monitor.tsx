import { router } from "expo-router"
import { useContext, useEffect, useState } from "react"
import { ActivityIndicator, Pressable, RefreshControl, ScrollView, Text, View } from "react-native"

import { deviceTimeZone } from "@/push/policy"
import type { ListedSession } from "@/sessions/api"
import { organize, shownOrder } from "@/sessions/organization"
import { TRIAGE_LABELS, type Triage, type TriageFilter } from "@/sessions/triage"
import { useOrganized } from "@/sessions/use-organized"
import { useTriage } from "@/sessions/use-triage"
import { StoreContext, useApp } from "@/store"
import { NEW_SESSION_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { SavedCopyNote } from "~/servers/saved-copy-note"
import { STATUS_STALE } from "~/sessions/session-list"
import { SessionRow } from "~/sessions/session-row"
import { RunningTerminals, useRefreshTerminals } from "~/terminal/running"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"

const RUNNING = "Running"
const FINISHED = "Recent finishes"
const RESUME = "Resume"
const SHOW_ALL = "Show all"
const NO_SESSIONS = "No sessions yet."
const START_ONE = "Start a session"
const PREVIEW_ROWS = 3

function otherSections({ needs, working, finished, all }: Triage, saved?: ListedSession[]): { label: string; rows: ListedSession[]; filter: TriageFilter }[] {
  if (saved) return [{ label: RESUME, rows: shownOrder(organize(saved, () => null)), filter: "all" }]
  const active = new Set([...needs, ...working, ...finished].map((row) => row.id))
  return [
    { label: RUNNING, rows: working, filter: "working" },
    { label: FINISHED, rows: finished, filter: "finished" },
    { label: RESUME, rows: all.filter((row) => !active.has(row.id)), filter: "all" },
  ]
}

function SessionGroup({ label, rows, showAll }: { label: string; rows: ListedSession[]; showAll?: () => void }) {
  const preview = rows.slice(0, PREVIEW_ROWS)
  return (
    <View>
      <View className="min-h-10 flex-row items-center gap-2 border-b border-border bg-muted pl-4">
        <Text accessibilityRole="header" className="shrink text-sm font-semibold text-foreground">{label}</Text>
        <Text className="text-xs tabular-nums text-muted-foreground">
          {rows.length > preview.length ? `${preview.length} of ${rows.length}` : rows.length}
        </Text>
        {showAll && (
          <Pressable accessibilityLabel={`${SHOW_ALL}: ${label}`} accessibilityRole="button" onPress={showAll} className="ml-auto min-h-12 flex-row items-center gap-1 px-4 active:bg-accent">
            <Text className="text-sm font-medium text-primary">{SHOW_ALL}</Text>
            <Icon icon={icons.forward} size="sm" className="text-primary" />
          </Pressable>
        )}
      </View>
      {preview.map((session) => <SessionRow key={session.id} session={session} />)}
    </View>
  )
}

export function Monitor({ connection, onWorkspace }: { connection: Pick<ServerConnection, "reconnect">; onWorkspace: (filter: TriageFilter) => void }) {
  const store = useContext(StoreContext)
  const online = useApp((state) => state.connection === "online")
  const statusLive = useApp((state) => state.statusLive)
  const listed = useApp((state) => state.listed)
  const saved = useApp((state) => state.listed === null ? state.savedCopy : null)
  const listError = useApp((state) => state.listError)
  const refreshSessions = useApp((state) => state.refreshSessions)
  const refreshLooked = useApp((state) => state.refreshLooked)
  const refreshNotifications = useApp((state) => state.refreshNotifications)
  const refreshTerminals = useRefreshTerminals()
  const [refreshing, setRefreshing] = useState(false)
  const triaged = useTriage(useOrganized())
  const needs = saved === null && triaged.needs.length > 0
  const groups = otherSections(triaged, saved?.listed).filter(({ rows }) => rows.length > 0)
  function show(filter: TriageFilter) {
    store?.getState().clearSearch()
    onWorkspace(filter)
  }
  const empty = !needs && groups.length === 0 && listError === null

  useEffect(() => {
    if (online && listed === null) void refreshSessions()
  }, [online, listed, refreshSessions])

  useEffect(() => {
    if (online) void refreshLooked()
  }, [online, listed, refreshLooked])

  useEffect(() => {
    if (online) void refreshNotifications(deviceTimeZone())
  }, [online, refreshNotifications])

  async function refresh() {
    setRefreshing(true)
    try {
      await connection.reconnect()
      if (store?.getState().connection === "online") {
        await Promise.all([refreshSessions(), refreshLooked(), refreshNotifications(deviceTimeZone()), refreshTerminals()])
      }
    } finally {
      setRefreshing(false)
    }
  }

  return (
    <ScrollView testID="sessions" className="flex-1" refreshControl={<RefreshControl refreshing={refreshing} onRefresh={refresh} />}>
      {saved !== null && <SavedCopyNote savedAt={saved.savedAt} />}
      {listed !== null && online && !statusLive && !refreshing && <Notice testID="status-stale" className={SCREEN_NOTICE} text={STATUS_STALE} />}
      {listError !== null && <Notice tone="danger" className={SCREEN_NOTICE} text={listError} />}
      {needs && <SessionGroup label={TRIAGE_LABELS.needs} rows={triaged.needs} showAll={() => show("needs")} />}
      <RunningTerminals />
      {groups.map(({ label, rows, filter }, index) => (
        <SessionGroup key={label} label={label} rows={rows} showAll={rows.length > PREVIEW_ROWS || (!needs && index === 0) ? () => show(filter) : undefined} />
      ))}
      {empty && (listed === null && saved === null ? <ActivityIndicator className="p-8" /> : (
        <EmptyState icon={icons.newSession} text={NO_SESSIONS} action={
          <Button testID="start-first-session" icon={icons.newSession} label={START_ONE} onPress={() => router.push(NEW_SESSION_ROUTE)} />
        } />
      ))}
    </ScrollView>
  )
}
