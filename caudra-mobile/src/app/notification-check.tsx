import { Redirect, Stack, useLocalSearchParams } from "expo-router"
import { useStore } from "zustand"

import { SETTINGS_ROUTE } from "~/navigation/routes"
import { NotificationCheck } from "~/push/notification-check"
import { useServers } from "~/servers/provider"

const TITLE = "Check notifications"

export default function NotificationCheckScreen() {
  const { server } = useLocalSearchParams<{ server?: string }>()
  const { registry } = useServers()
  const paired = useStore(registry.state, (state) => state.servers.some(({ id }) => id === server))
  if (!server || !paired) return <Redirect href={SETTINGS_ROUTE} />
  return <>
    <Stack.Screen options={{ title: TITLE }} />
    <NotificationCheck server={server} />
  </>
}
