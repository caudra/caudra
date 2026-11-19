import { Pressable, Text, View } from "react-native"
import { router } from "expo-router"
import { useStore } from "zustand"

import { versionNotice } from "@/connection/compatibility"
import { bestFailure, CONNECTION_NOTES } from "@/connection/diagnosis"
import { useApp } from "@/store"
import { PAIR_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import type { AddressKind } from "~/servers/address"
import { mobileConnectionNote } from "~/servers/recovery"

const PAIR_AGAIN = "Pair again"
const TRY_AGAIN = "Try again"

/** What keeps the shown server from answering, with the way out of it. */
export function ConnectionNote({ connection, kind }: { connection: Pick<ServerConnection, "wake" | "probeFailure">; kind?: AddressKind }) {
  const state = useApp((app) => app.connection)
  const failure = useApp((app) => app.connectionFailure)
  const version = useApp((app) => versionNotice(app.info?.version))
  const probed = useStore(connection.probeFailure)
  const note = {
    online: version,
    connecting: "Connecting…",
    unreachable: mobileConnectionNote(bestFailure(failure ?? "unreachable", probed ?? "unreachable"), kind),
    "signed-out": CONNECTION_NOTES["signed-out"],
  }[state]
  if (!note) return null
  return (
    <View testID="connection-note" className="gap-2 border-b border-border bg-muted px-4 py-2">
      <Text className="text-sm text-muted-foreground">{note}</Text>
      {(state === "signed-out" || (state === "unreachable" && (probed === "pairing-unreadable" || probed === "unpaired-address"))) && (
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
