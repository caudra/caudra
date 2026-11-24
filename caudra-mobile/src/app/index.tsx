import { useState } from "react"
import { View } from "react-native"
import { Redirect, router, Stack } from "expo-router"
import { useStore } from "zustand"

import { useLastScreen } from "~/navigation/remember-screen"
import { INBOX_ROUTE, NEW_SESSION_ROUTE, PAIR_ROUTE, SETTINGS_ROUTE } from "~/navigation/routes"
import { ConnectionNote } from "~/servers/connection-note"
import { RouteLabel } from "~/servers/route-label"
import { ServerSwitcher } from "~/servers/server-switcher"
import { useServers } from "~/servers/provider"
import { serverName } from "~/servers/server-name"
import { NEW_SESSION } from "~/sessions/new-session"
import { SessionList } from "~/sessions/session-list"
import { NewTerminalSheet } from "~/terminal/new-terminal"
import { NEW_TERMINAL } from "~/terminal/switcher"
import { icons } from "~/ui/icons"
import { HeaderAction } from "~/workbench/header-action"

const INBOX = "Inbox"
const SETTINGS = "Settings"

export default function Home() {
  useLastScreen(null)
  const { registry, active } = useServers()
  const shown = useStore(registry.state, (state) => state.servers.find((server) => server.id === active?.id))
  const [choosingTerminal, setChoosingTerminal] = useState(false)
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
      <View className="flex-row justify-end px-4 pt-2">
        <RouteLabel connection={active} />
      </View>
      <ConnectionNote connection={active} kind={shown?.addresses.find((address) => address.url === shown.lastWorking)?.kind} />
      <SessionList connection={active} serverName={shown && serverName(shown)} />
      {choosingTerminal && <NewTerminalSheet onClose={() => setChoosingTerminal(false)} />}
    </View>
  )
}
