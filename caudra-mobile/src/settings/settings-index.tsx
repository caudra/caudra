import { useCallback, useMemo, useState } from "react"
import { BackHandler, Share, Text, TextInput, View } from "react-native"
import Constants from "expo-constants"
import { router, Stack, useFocusEffect } from "expo-router"
import type { LucideIcon } from "lucide-react-native"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { collectDiagnostics } from "~/diagnostics/collect"
import { diagnosticsReport } from "~/diagnostics/report"
import { PAIR_ROUTE } from "~/navigation/routes"
import { usePush } from "~/push/provider"
import { MERGE, SAME_SERVER, sameServerGroups } from "~/servers/merge"
import { useServers } from "~/servers/provider"
import type { ServerRecord } from "~/servers/registry"
import { useRouteSheet } from "~/servers/route-label"
import { serverName } from "~/servers/server-name"
import { useReached } from "~/servers/setup-checklist"
import { CHAT_SETTINGS_ROUTE, CHATS_TITLE, NOTIFICATION_SETTINGS_ROUTE, NOTIFICATIONS_TITLE, PLACES, serverSettingsHref, SETTINGS_TITLE, TERMINAL_SETTINGS_ROUTE, TERMINAL_TITLE, type Place } from "~/settings/pages"
import { SUPPORTED, useServerPush } from "~/settings/push"
import { SettingsGroup, SettingsRow, SettingsScroll } from "~/settings/rows"
import { EXPORT_DIAGNOSTICS, matchSettings, PAIR_ANOTHER, settingsEntries } from "~/settings/search"
import { BACK_SENDS_ESCAPE, choicesSummary, FULL_SCREEN, phonePushSummary, SCREEN_STAYS_ON, serverSummary, VOLUME_KEYS } from "~/settings/summary"
import { useTerminalPreference } from "~/terminal/preferences"
import { Button } from "~/ui/button"
import { EmptyState } from "~/ui/empty-state"
import { useFullScreenChoice } from "~/ui/full-screen"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { useKeepAwakeChoice } from "~/ui/keep-awake"
import { Notice } from "~/ui/notice"
import type { ScreenKind } from "~/ui/screen-choices"
import { push } from "../../modules/push"
import { terminalKeys } from "../../modules/terminal-keys"

const APP_NAME = "Caudra"
const SEARCH = "Search settings"
const CLEAR_SEARCH = "Clear search"
const NO_MATCH = "No setting matches your search."
const RESULTS = "Results"
const THIS_SERVER = "This server"
const THIS_PHONE = "This phone"
const OTHER_SERVERS = "Other servers"
const PAIRED_SERVERS = "Paired servers"
const ABOUT = "About"
const EXPORT_SUMMARY = "Share a report of versions, connection and push state"
const EXPORT_DETAIL = "The report leaves out prompts, titles, server names, addresses, paths and tokens, and the app uploads nothing itself."
const DIAGNOSTICS_TITLE = "Caudra diagnostics"
const PLACE_ICONS: Record<Place, LucideIcon> = { usage: icons.usage, terminals: icons.terminal, archived: icons.archive, devices: icons.devices }

/** Entries that reach one server, and the action that keeps one of them. */
function SameServerNotice({ group }: { group: readonly ServerRecord[] }) {
  const { merge } = useServers()
  const [busy, setBusy] = useState(false)
  const first = group[0]!.id

  async function press() {
    setBusy(true)
    try {
      await merge(group.map(({ id }) => id))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Notice testID={`same-server-${first}`} tone="warning" text={`${SAME_SERVER}: ${group.map(serverName).join(", ")}`} action={
      <Button testID={`same-server-merge-${first}`} label={MERGE} busy={busy} onPress={() => void press()} />
    } />
  )
}

function ServerRow({ server, testID }: { server: ServerRecord; testID: string }) {
  const { connectionFor } = useServers()
  const connection = connectionFor(server.id)
  const reached = useReached(connection)
  const route = useRouteSheet(connection).title
  const { summary } = useServerPush(server.id)
  const line = serverSummary(reached, route, summary)
  return <SettingsRow testID={testID} icon={icons.server} title={serverName(server)} summary={line.text} tone={line.tone} onPress={() => router.push(serverSettingsHref(server.id))} />
}

function useScreenChoices(kind: ScreenKind): (string | false)[] {
  return [useFullScreenChoice(kind) && FULL_SCREEN, useKeepAwakeChoice(kind) && SCREEN_STAYS_ON]
}

function PhoneGroup() {
  const manager = usePush()
  const { allowed, channels } = useStore(manager.device)
  const notifications = phonePushSummary({ supported: SUPPORTED, allowed, channels: push ? channels : null })
  const terminal = useScreenChoices("terminal")
  const volumeKeys = useTerminalPreference("volumeKeys")
  const backSendsEscape = useTerminalPreference("backSendsEscape")
  const chat = useScreenChoices("chat")
  const keys = terminalKeys ? [volumeKeys && VOLUME_KEYS, backSendsEscape && BACK_SENDS_ESCAPE] : []
  return (
    <SettingsGroup title={THIS_PHONE}>
      <SettingsRow testID="settings-notifications" icon={icons.notifications} title={NOTIFICATIONS_TITLE} summary={notifications.text} tone={notifications.tone}
        onPress={() => router.push(NOTIFICATION_SETTINGS_ROUTE)} />
      <SettingsRow testID="settings-terminal" icon={icons.terminal} title={TERMINAL_TITLE} summary={choicesSummary([...terminal, ...keys])} onPress={() => router.push(TERMINAL_SETTINGS_ROUTE)} />
      <SettingsRow testID="settings-chats" icon={icons.chats} title={CHATS_TITLE} summary={choicesSummary(chat)} onPress={() => router.push(CHAT_SETTINGS_ROUTE)} />
    </SettingsGroup>
  )
}

function ExportDiagnostics() {
  const { registry, connectionFor } = useServers()
  const manager = usePush()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function share() {
    setBusy(true)
    setError(null)
    try {
      const report = diagnosticsReport(await collectDiagnostics(registry, connectionFor, manager))
      await Share.share({ title: DIAGNOSTICS_TITLE, message: report })
    } catch (cause) {
      setError(errorMessage(cause))
    } finally {
      setBusy(false)
    }
  }

  return (
    <View className="gap-2">
      <SettingsGroup title={ABOUT} footer={EXPORT_DETAIL}>
        <SettingsRow testID="export-diagnostics" icon={icons.diagnostics} title={EXPORT_DIAGNOSTICS} summary={EXPORT_SUMMARY} chevron={false} busy={busy} onPress={() => void share()} />
      </SettingsGroup>
      {error && <Notice tone="danger" text={error} />}
    </View>
  )
}

function SearchField({ words, onChange }: { words: string; onChange: (words: string) => void }) {
  return (
    <View className="flex-row items-center gap-2 rounded-lg border border-border px-3">
      <Icon icon={icons.search} size="sm" className="text-muted-foreground" />
      <TextInput testID="settings-search" accessibilityLabel={SEARCH} placeholder={SEARCH} placeholderTextColorClassName="accent-muted-foreground"
        value={words} onChangeText={onChange} returnKeyType="search" autoCorrect={false} autoCapitalize="none" className="min-h-12 flex-1 text-base text-foreground" />
      {words !== "" && <IconButton testID="settings-search-clear" icon={icons.deny} size="sm" label={CLEAR_SEARCH} onPress={() => onChange("")} />}
    </View>
  )
}

/** Settings as an index: the shown server and its screens, this phone's choices, the other paired servers, and diagnostics, each opening its own page. */
export function SettingsIndex() {
  const { registry } = useServers()
  const servers = useStore(registry.state, (state) => state.servers)
  const activeId = useStore(registry.state, (state) => state.activeId)
  const shown = servers.find((server) => server.id === activeId)
  const others = servers.filter((server) => server !== shown)
  const sameServers = useMemo(() => sameServerGroups(servers, registry.storageFor), [servers, registry])
  const [words, setWords] = useState("")
  const entries = useMemo(() => settingsEntries({
    server: shown ? { id: shown.id, name: serverName(shown) } : null,
    pushSupported: SUPPORTED,
    pushServices: !!push,
    terminalKeys: !!terminalKeys,
  }), [shown])
  const results = matchSettings(entries, words)

  useFocusEffect(useCallback(() => {
    if (words === "") return
    const subscription = BackHandler.addEventListener("hardwareBackPress", () => {
      setWords("")
      return true
    })
    return () => subscription.remove()
  }, [words]))

  return (
    <>
      <Stack.Screen options={{ title: SETTINGS_TITLE }} />
      <SettingsScroll>
        <SearchField words={words} onChange={setWords} />
        {words.trim() !== "" ? (
          results.length === 0
            ? <EmptyState testID="settings-no-match" icon={icons.search} text={NO_MATCH} />
            : <SettingsGroup title={RESULTS}>
              {results.map(({ key, title, page, href }) => (
                <SettingsRow key={key} testID={`settings-result-${key}`} icon={icons.forward} title={title} summary={page} onPress={() => router.push(href)} />
              ))}
            </SettingsGroup>
        ) : <>
          {sameServers.map((group) => <SameServerNotice key={group[0]!.id} group={group} />)}
          {shown && <SettingsGroup title={THIS_SERVER}>
            <ServerRow server={shown} testID="settings-this-server" />
            {PLACES.map(({ key, title, summary, route }) => (
              <SettingsRow key={key} testID={key === "devices" ? `settings-devices-${shown.id}` : `settings-${key}`} icon={PLACE_ICONS[key]} title={title} summary={summary}
                onPress={() => router.push(route)} />
            ))}
          </SettingsGroup>}
          <PhoneGroup />
          <SettingsGroup title={shown ? OTHER_SERVERS : PAIRED_SERVERS}>
            {others.map((server) => <ServerRow key={server.id} server={server} testID={`settings-server-${server.id}`} />)}
            <SettingsRow testID="settings-pair" icon={icons.add} title={PAIR_ANOTHER} onPress={() => router.push(PAIR_ROUTE)} />
          </SettingsGroup>
          <ExportDiagnostics />
          <Text className="px-1 text-sm text-muted-foreground">{APP_NAME} {Constants.expoConfig?.version ?? ""}</Text>
        </>}
      </SettingsScroll>
    </>
  )
}
