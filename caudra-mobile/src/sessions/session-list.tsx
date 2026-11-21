import { useEffect, useMemo, useState } from "react"
import { ActivityIndicator, FlatList, Pressable, RefreshControl, ScrollView, SectionList, Text, TextInput, View } from "react-native"
import { router } from "expo-router"
import { useShallow } from "zustand/react/shallow"

import { nodeOf, SELF_NODE } from "@/lib/node"
import { placeOf } from "@/projects/api"
import { deviceTimeZone } from "@/push/policy"
import type { ListedSession, SessionMatch } from "@/sessions/api"
import { organize, shownOrder } from "@/sessions/organization"
import { GROUPING_LABELS, GROUPINGS, groupRows, TRIAGE_FILTERS, TRIAGE_LABELS, type Grouping, type TriageFilter } from "@/sessions/triage"
import { useOrganized } from "@/sessions/use-organized"
import { useTriage } from "@/sessions/use-triage"
import { nodeLabel, projectsOf, useApp, type AppState } from "@/store"
import { chatHref, NEW_SESSION_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import { SavedCopyNote } from "~/servers/saved-copy-note"
import { placeLine, SessionRow } from "~/sessions/session-row"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const NO_SESSIONS = "No sessions yet."
const START_ONE = "Start a session"
export const INBOX_EMPTY = "Nothing needs you."
const SHOW_ALL = "Show all sessions"
const NOTHING_WORKING = "Nothing is working."
const NOTHING_FINISHED = "Nothing finished since you looked."
export const STATUS_STALE = "Reconnecting. Status may be out of date."
const SEARCH_PLACEHOLDER = "Search sessions"
const SEARCH_LABEL = "Search"
const CLEAR_SEARCH = "Clear search"
const SEARCHING = "Searching…"
const NO_MATCHES = "No session matches."
const STILL_INDEXING = "Still indexing. More may match soon."
const THIS_SERVER = "This server"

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

/** An empty inbox: the visit did what it came for. */
function InboxEmpty({ showAll }: { showAll: () => void }) {
  return (
    <View testID="inbox-empty" className="items-center gap-4 p-8">
      <Icon icon={icons.approve} size="lg" className="text-primary" />
      <Text className="text-center text-base text-foreground">{INBOX_EMPTY}</Text>
      <Pressable accessibilityRole="button" onPress={showAll} className="rounded-md border border-border px-4 py-3 active:bg-accent">
        <Text className="text-foreground">{SHOW_ALL}</Text>
      </Pressable>
    </View>
  )
}

function Empty({ filter, showAll }: { filter: TriageFilter; showAll: () => void }) {
  if (filter === "needs") return <InboxEmpty showAll={showAll} />
  if (filter === "all") return <NoSessions />
  return <Text className="p-8 text-center text-muted-foreground">{filter === "working" ? NOTHING_WORKING : NOTHING_FINISHED}</Text>
}

function Chip({ testID, label, selected, onPress }: { testID: string; label: string; selected: boolean; onPress: () => void }) {
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityState={{ selected }}
      onPress={onPress}
      className={`min-h-[44px] justify-center rounded-full border px-3 ${selected ? "border-primary bg-primary" : "border-border active:bg-accent"}`}
    >
      <Text className={`text-sm ${selected ? "text-primary-foreground" : "text-foreground"}`}>{label}</Text>
    </Pressable>
  )
}

/** The machine or the project a grouped row lists under. */
function groupOf(state: AppState, grouping: Grouping, serverName: string | undefined, row: ListedSession): { key: string; label: string } {
  const node = nodeOf(row)
  if (grouping === "machine") return { key: node, label: node === SELF_NODE ? (serverName ?? THIS_SERVER) : nodeLabel(state, node) }
  const root = placeOf(row.cwd, projectsOf(state, node) ?? [])?.root ?? row.cwd
  return { key: `${node}\n${root}`, label: placeLine(state, row) }
}

function SearchResults({ matches, indexing, error }: { matches: SessionMatch[] | null; indexing: boolean; error: string | null }) {
  return (
    <FlatList
      testID="search-results"
      data={matches ?? []}
      keyExtractor={(match) => match.id}
      keyboardShouldPersistTaps="handled"
      renderItem={({ item }) => (
        <Pressable testID={`match-${item.id}`} accessibilityRole="button" onPress={() => router.push(chatHref(nodeOf(item), item.id))} className="gap-1 border-b border-border px-4 py-3 active:bg-accent">
          <Text numberOfLines={1} className="text-base text-foreground">{item.title}</Text>
          <Text numberOfLines={2} className="text-sm text-muted-foreground">
            {item.snippet.map((segment, index) => (
              <Text key={index} className={segment.matched ? "font-semibold text-foreground" : undefined}>{segment.text}</Text>
            ))}
          </Text>
        </Pressable>
      )}
      ListHeaderComponent={
        <>
          {error !== null && <Text className="px-4 py-2 text-sm text-destructive">{error}</Text>}
          {indexing && <Text className="px-4 py-2 text-sm text-muted-foreground">{STILL_INDEXING}</Text>}
        </>
      }
      ListEmptyComponent={<Text className="p-8 text-center text-muted-foreground">{matches === null ? SEARCHING : NO_MATCHES}</Text>}
    />
  )
}

/** The home's triage: what needs the user, what works, what finished since
 * anyone looked, and every session, searchable and grouped by project or
 * machine. Until the server lists its sessions, the ones the app saved of it. */
export function SessionList({ connection, serverName }: { connection: Pick<ServerConnection, "wake">; serverName?: string }) {
  const online = useApp((state) => state.connection === "online")
  const unlisted = useApp((state) => state.listed === null)
  const statusLive = useApp((state) => state.statusLive)
  const listError = useApp((state) => state.listError)
  const nextCursor = useApp((state) => state.nextCursor)
  const refreshSessions = useApp((state) => state.refreshSessions)
  const refreshLooked = useApp((state) => state.refreshLooked)
  const refreshNotifications = useApp((state) => state.refreshNotifications)
  const showMore = useApp((state) => state.showMore)
  const search = useApp((state) => state.search)
  const searchSessions = useApp((state) => state.searchSessions)
  const clearSearch = useApp((state) => state.clearSearch)
  const saved = useApp((state) => (state.listed === null ? state.savedCopy : null))
  const listed = useApp((state) => state.listed)
  const triaged = useTriage(useOrganized())
  const savedRows = useMemo(() => (saved === null ? null : shownOrder(organize(saved.listed, () => null))), [saved])
  const [picked, setPicked] = useState<TriageFilter | null>(null)
  const [grouping, setGrouping] = useState<Grouping>("none")
  const [words, setWords] = useState(search?.words ?? "")
  const [refreshing, setRefreshing] = useState(false)
  const needsSome = triaged.needs.length > 0
  const filter = saved !== null ? "all" : (picked ?? "all")
  const rows = savedRows ?? triaged[filter]
  const places = useApp(useShallow((state) => (grouping === "none" ? [] : rows.map((row) => groupOf(state, grouping, serverName, row)).flatMap(({ key, label }) => [key, label]))))
  const index = new Map(rows.map((row, at) => [row.id, 2 * at]))
  const groups = groupRows(rows, grouping, (row) => {
    const at = index.get(row.id)!
    return { key: places[at]!, label: places[at + 1]! }
  })

  useEffect(() => {
    if (online && unlisted) void refreshSessions()
  }, [online, unlisted, refreshSessions])

  useEffect(() => {
    if (online) void refreshLooked()
  }, [online, listed, refreshLooked])

  useEffect(() => {
    if (online) void refreshNotifications(deviceTimeZone())
  }, [online, refreshNotifications])

  useEffect(() => {
    if (picked === null && !unlisted) setPicked(needsSome ? "needs" : "all")
  }, [picked, unlisted, needsSome])

  async function refresh() {
    setRefreshing(true)
    try {
      await (online ? Promise.all([refreshSessions(), refreshLooked(), refreshNotifications(deviceTimeZone())]) : connection.wake())
    } finally {
      setRefreshing(false)
    }
  }

  function clear() {
    setWords("")
    clearSearch()
  }

  return (
    <View className="flex-1">
      {saved !== null && <SavedCopyNote savedAt={saved.savedAt} />}
      {saved === null && online && !statusLive && !unlisted && (
        <Text testID="status-stale" className="border-b border-border bg-muted px-4 py-2 text-sm text-muted-foreground">
          {STATUS_STALE}
        </Text>
      )}
      <View className="flex-row items-center gap-2 border-b border-border px-4">
        <Icon icon={icons.search} size="sm" className="text-muted-foreground" />
        <TextInput
          testID="session-search"
          accessibilityLabel={SEARCH_LABEL}
          value={words}
          onChangeText={setWords}
          onSubmitEditing={() => void searchSessions(words)}
          placeholder={SEARCH_PLACEHOLDER}
          returnKeyType="search"
          className="min-h-[44px] flex-1 text-base text-foreground"
        />
        {(search !== null || words !== "") && <IconButton icon={icons.deny} size="sm" label={CLEAR_SEARCH} onPress={clear} />}
      </View>
      {search === null && (
        <ScrollView horizontal showsHorizontalScrollIndicator={false} className="grow-0" contentContainerClassName="gap-2 px-4 py-2">
          {TRIAGE_FILTERS.map((each) => (
            <Chip
              key={each}
              testID={`filter-${each}`}
              label={each === "all" ? TRIAGE_LABELS[each] : `${TRIAGE_LABELS[each]} ${triaged[each].length}`}
              selected={filter === each}
              onPress={() => setPicked(filter === each ? "all" : each)}
            />
          ))}
          <Chip
            testID="grouping"
            label={GROUPING_LABELS[grouping]}
            selected={grouping !== "none"}
            onPress={() => setGrouping(GROUPINGS[(GROUPINGS.indexOf(grouping) + 1) % GROUPINGS.length]!)}
          />
        </ScrollView>
      )}
      {search !== null ? (
        <SearchResults matches={search.matches} indexing={search.indexing} error={search.error} />
      ) : (
        <SectionList
          testID="sessions"
          sections={groups.map((group) => ({ key: group.key, label: group.label, data: group.rows }))}
          keyExtractor={(row) => row.id}
          renderItem={({ item }) => <SessionRow session={item} />}
          renderSectionHeader={({ section }) =>
            section.label === "" ? null : (
              <Text accessibilityRole="header" className="border-b border-border bg-muted px-4 py-1 text-xs font-medium text-muted-foreground">
                {section.label}
              </Text>
            )
          }
          stickySectionHeadersEnabled
          refreshControl={<RefreshControl refreshing={refreshing} onRefresh={() => void refresh()} />}
          onEndReached={() => {
            if (filter === "all" || filter === "finished") void showMore()
          }}
          ListHeaderComponent={listError !== null ? <Text className="px-4 py-2 text-sm text-destructive">{listError}</Text> : undefined}
          ListFooterComponent={nextCursor !== null && (filter === "all" || filter === "finished") ? <ActivityIndicator className="p-4" /> : undefined}
          ListEmptyComponent={unlisted && saved === null ? <ActivityIndicator className="p-8" /> : <Empty filter={filter} showAll={() => setPicked("all")} />}
        />
      )}
    </View>
  )
}
