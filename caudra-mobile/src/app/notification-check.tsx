import { Stack, useLocalSearchParams } from "expo-router"

import { NotificationCheck } from "~/push/notification-check"

const TITLE = "Check notifications"

export default function NotificationCheckScreen() {
  const { server } = useLocalSearchParams<{ server: string }>()
  return <>
    <Stack.Screen options={{ title: TITLE }} />
    <NotificationCheck server={server} />
  </>
}
