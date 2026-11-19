import { Text, View } from "react-native"
import { useSyncExternalStore } from "react"
import type { ServerConnection } from "~/servers/connection"

const SERVER = "Server reached"
const NOTIFICATIONS = "Notifications allowed"
const ACCEPTED = "Push service accepted the test"
const YES = "Yes"
const NOT_YET = "Not yet"
const NO_CONNECTION = () => () => {}

export function useReached(connection: ServerConnection | null | undefined) {
  return useSyncExternalStore(connection?.store.subscribe ?? NO_CONNECTION, () => connection?.store.getState().connection === "online")
}

export function SetupChecklist({ reached, allowed, accepted }: { reached: boolean; allowed: boolean; accepted: boolean }) {
  const steps = { [SERVER]: reached, [NOTIFICATIONS]: allowed, [ACCEPTED]: accepted }
  return (
    <View className="gap-1">
      {Object.entries(steps).map(([label, done]) => (
        <Text key={label} className="text-sm text-muted-foreground">{label}: {done ? YES : NOT_YET}</Text>
      ))}
    </View>
  )
}
