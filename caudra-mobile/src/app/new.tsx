import { View } from "react-native"
import { Stack } from "expo-router"

import { ConnectionNote } from "~/servers/connection-note"
import { ServerScreen } from "~/servers/server-screen"
import { NEW_SESSION, NewSession } from "~/sessions/new-session"

export default function NewSessionScreen() {
  return (
    <ServerScreen>
      {(connection) => (
        <View className="flex-1 bg-background">
          <Stack.Screen options={{ title: NEW_SESSION }} />
          <ConnectionNote connection={connection} />
          <NewSession />
        </View>
      )}
    </ServerScreen>
  )
}
