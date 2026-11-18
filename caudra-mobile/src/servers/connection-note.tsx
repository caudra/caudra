import { Pressable, Text, View } from "react-native"
import { router } from "expo-router"

import { useApp, type Connection } from "@/store"
import { PAIR_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"

const PAIR_AGAIN = "Pair again"
const TRY_AGAIN = "Try again"
const CONNECTION_NOTES: Record<Exclude<Connection, "online">, string> = {
  connecting: "Connecting…",
  unreachable: "Caudra cannot reach the server and keeps trying its addresses.",
  "signed-out": "This phone is signed out of the server.",
}

/** What keeps the shown server from answering, with the way out of it. */
export function ConnectionNote({ connection }: { connection: ServerConnection }) {
  const state = useApp((app) => app.connection)
  if (state === "online") return null
  return (
    <View testID="connection-note" className="gap-2 border-b border-border bg-muted px-4 py-2">
      <Text className="text-sm text-muted-foreground">{CONNECTION_NOTES[state]}</Text>
      {state === "signed-out" && (
        <Pressable onPress={() => router.push(PAIR_ROUTE)}>
          <Text className="text-primary">{PAIR_AGAIN}</Text>
        </Pressable>
      )}
      {state === "unreachable" && (
        <Pressable testID="connection-retry" onPress={() => void connection.wake()}>
          <Text className="text-primary">{TRY_AGAIN}</Text>
        </Pressable>
      )}
    </View>
  )
}
