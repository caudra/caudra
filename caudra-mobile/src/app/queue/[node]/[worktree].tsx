import { Text, View } from "react-native"
import { Stack, useLocalSearchParams } from "expo-router"

import { INVALID_QUEUE_LINK, ProjectQueue } from "~/dispatch/project-queue"
import { queuePlaceOf } from "~/navigation/routes"
import { ConnectionNote } from "~/servers/connection-note"
import { ServerScreen } from "~/servers/server-screen"
import { PROJECT_QUEUE } from "~/sessions/new-session"

export default function QueueScreen() {
  const place = queuePlaceOf(useLocalSearchParams())
  return (
    <ServerScreen>
      {(connection) => (
        <View className="flex-1 bg-background">
          <Stack.Screen options={{ title: PROJECT_QUEUE }} />
          <ConnectionNote connection={connection} />
          {place === undefined ? (
            <Text testID="queue-invalid" className="p-4 text-sm text-destructive">
              {INVALID_QUEUE_LINK}
            </Text>
          ) : (
            <ProjectQueue key={JSON.stringify(place)} place={place} />
          )}
        </View>
      )}
    </ServerScreen>
  )
}
