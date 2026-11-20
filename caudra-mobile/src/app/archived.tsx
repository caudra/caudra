import { Stack } from "expo-router"

import { ServerScreen } from "~/servers/server-screen"
import { ArchivedSessions } from "~/sessions/archived"

const TITLE = "Archived sessions"

export default function ArchivedScreen() {
  return (
    <ServerScreen>
      {() => (
        <>
          <Stack.Screen options={{ title: TITLE }} />
          <ArchivedSessions />
        </>
      )}
    </ServerScreen>
  )
}
