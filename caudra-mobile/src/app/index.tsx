import { Activity, useCallback, useState } from "react"
import { BackHandler, Pressable, Text, View } from "react-native"
import { Redirect, router, Stack, useFocusEffect } from "expo-router"
import { useStore } from "zustand"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { useIncognito } from "@/incognito"
import type { TriageFilter } from "@/sessions/triage"
import { useLastScreen } from "~/navigation/remember-screen"
import { INBOX_ROUTE, NEW_SESSION_ROUTE, PAIR_ROUTE, SETTINGS_ROUTE } from "~/navigation/routes"
import { ConnectionNote } from "~/servers/connection-note"
import { ServerSwitcher } from "~/servers/server-switcher"
import { useServers } from "~/servers/provider"
import { serverName } from "~/servers/server-name"
import { NEW_SESSION, OPEN_INCOGNITO } from "~/sessions/new-session"
import { Workspace } from "~/sessions/workspace"
import { Apps } from "~/apps/apps"
import { Monitor } from "~/home/monitor"
import { Button } from "~/ui/button"
import { Icon } from "~/ui/icon"
import { NewTerminalSheet } from "~/terminal/new-terminal"
import { NEW_TERMINAL } from "~/terminal/switcher"
import { icons } from "~/ui/icons"
import { HeaderAction } from "~/workbench/header-action"

const INBOX = "Inbox"
const SETTINGS = "Settings"
const DESTINATIONS = [
  { key: "home", label: "Home", icon: icons.home },
  { key: "workspace", label: "Workspace", icon: icons.folder },
  { key: "apps", label: "Apps", icon: icons.apps },
] as const
type Destination = typeof DESTINATIONS[number]["key"]

function IncognitoShortcut() {
  const open = useIncognito(chats => Object.keys(chats).length > 0)
  return open && <Button testID="open-incognito" tone="ghost" icon={icons.incognito} label={OPEN_INCOGNITO} onPress={() => router.push(NEW_SESSION_ROUTE)} />
}

export default function Home() {
  useLastScreen(null)
  const { registry, active } = useServers()
  const shown = useStore(registry.state, (state) => state.servers.find((server) => server.id === active?.id))
  const [choosingTerminal, setChoosingTerminal] = useState(false)
  const [page, setPage] = useState<Destination>("home")
  const [target, setTarget] = useState<{ server: string; filter: TriageFilter; key: number }>()
  const { bottom } = useSafeAreaInsets()
  useFocusEffect(useCallback(() => {
    if (page === "home") return
    const subscription = BackHandler.addEventListener("hardwareBackPress", () => {
      setPage("home")
      return true
    })
    return () => subscription.remove()
  }, [page]))
  if (active === null) return <Redirect href={PAIR_ROUTE} />
  return (
    <View className="flex-1 bg-background">
      <Stack.Screen
        options={{
          title: shown && serverName(shown),
          headerTitle: ({ tintColor }) => <ServerSwitcher tint={tintColor} />,
          headerLeft: ({ tintColor }) => <HeaderAction testID="open-inbox" label={INBOX} icon={icons.inbox} tint={tintColor} onPress={() => router.push(INBOX_ROUTE)} />,
          headerRight: ({ tintColor }) => <View className="flex-row">
            <HeaderAction testID="new-terminal" label={NEW_TERMINAL} icon={icons.terminal} tint={tintColor} onPress={() => setChoosingTerminal(true)} />
            <HeaderAction testID="new-session" label={NEW_SESSION} icon={icons.newSession} tint={tintColor} onPress={() => router.push(NEW_SESSION_ROUTE)} />
            <HeaderAction testID="settings" label={SETTINGS} icon={icons.settings} tint={tintColor} onPress={() => router.push(SETTINGS_ROUTE)} />
          </View>,
        }}
      />
      <ConnectionNote connection={active} kind={shown?.addresses.find((address) => address.url === shown.lastWorking)?.kind} />
      <IncognitoShortcut />
      <View className="flex-1" key={active.id}>
        {page === "home" && <Monitor connection={active} onWorkspace={filter => {
          setTarget(previous => ({ server: active.id, filter, key: (previous?.key ?? 0) + 1 }))
          setPage("workspace")
        }} />}
        <Activity mode={page === "workspace" ? "visible" : "hidden"}>
          <Workspace key={target?.key} connection={active} initialFilter={target?.server === active.id ? target.filter : undefined} />
        </Activity>
        <Activity mode={page === "apps" ? "visible" : "hidden"}><Apps media={active.media} /></Activity>
      </View>
      <View className="flex-row border-t border-border bg-background px-2 pt-1" style={{ paddingBottom: bottom }} accessibilityRole="tablist">
        {DESTINATIONS.map(({ key, label, icon }) => {
          const current = page === key
          return <Pressable key={key} testID={`nav-${key}`} accessibilityRole="tab" accessibilityLabel={label} accessibilityState={{ selected: current }}
            onPress={() => setPage(key)} className="min-h-16 flex-1 items-center justify-center gap-1 py-1 active:opacity-60">
            <View className={`items-center rounded-full px-5 py-1 ${current ? "bg-secondary" : ""}`}>
              <Icon icon={icon} className={current ? "text-foreground" : "text-muted-foreground"} />
            </View>
            <Text className={current ? "text-xs font-semibold text-foreground" : "text-xs text-muted-foreground"}>{label}</Text>
          </Pressable>
        })}
      </View>
      {choosingTerminal && <NewTerminalSheet onClose={() => setChoosingTerminal(false)} />}
    </View>
  )
}
