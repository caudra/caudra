import { Stack } from "expo-router"

import { Inbox } from "~/inbox/inbox-screen"
import { ServerScreen } from "~/servers/server-screen"

export default function InboxScreen() {
  return (
    <ServerScreen>
      {() => (
        <>
          <Stack.Screen options={{ title: "Inbox" }} />
          <Inbox />
        </>
      )}
    </ServerScreen>
  )
}
