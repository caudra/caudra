import { Redirect, Stack, useLocalSearchParams } from "expo-router"

import { WATCH } from "@/watch/presentation"
import { WatchScreen } from "~/inbox/watch-screen"
import { INBOX_ROUTE } from "~/navigation/routes"
import { ServerScreen } from "~/servers/server-screen"

export default function WatchRoute() {
  const { id } = useLocalSearchParams<{ id: string }>()
  if (!id || typeof id !== "string") return <Redirect href={INBOX_ROUTE} />
  return (
    <ServerScreen>
      {() => <>
        <Stack.Screen options={{ title: WATCH }} />
        <WatchScreen key={id} id={id} />
      </>}
    </ServerScreen>
  )
}
