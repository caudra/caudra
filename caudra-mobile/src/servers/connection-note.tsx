import { router } from "expo-router"
import { useStore } from "zustand"

import { versionNotice } from "@/connection/compatibility"
import { bestFailure, CONNECTION_NOTES } from "@/connection/diagnosis"
import { useApp } from "@/store"
import { PAIR_ROUTE } from "~/navigation/routes"
import type { ServerConnection } from "~/servers/connection"
import type { AddressKind } from "~/servers/address"
import { mobileConnectionNote } from "~/servers/recovery"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"

const PAIR_AGAIN = "Pair again"
const TRY_AGAIN = "Try again"

/** What keeps the shown server from answering, with the way out of it. */
export function ConnectionNote({ connection, kind }: { connection: Pick<ServerConnection, "wake" | "probeFailure">; kind?: AddressKind }) {
  const state = useApp((app) => app.connection)
  const failure = useApp((app) => app.connectionFailure)
  const version = useApp((app) => versionNotice(app.info?.version))
  const probed = useStore(connection.probeFailure)
  const shown = bestFailure(failure ?? "unreachable", probed ?? "unreachable")
  const note = {
    online: version,
    connecting: "Connecting…",
    unreachable: mobileConnectionNote(shown, kind),
    "signed-out": CONNECTION_NOTES["signed-out"],
  }[state]
  if (!note) return null
  const canPair = state === "signed-out" || (state === "unreachable" && (probed === "pairing-unreadable" || probed === "unpaired-address" || (shown === "tls" && kind === "connect")))
  return (
    <Notice testID="connection-note" className={SCREEN_NOTICE} text={note} tone={state === "unreachable" || state === "signed-out" ? "warning" : "info"}
      action={<>
        {canPair && <Button label={PAIR_AGAIN} icon={icons.scan} onPress={() => router.push(PAIR_ROUTE)} />}
        {state === "unreachable" && <Button testID="connection-retry" label={TRY_AGAIN} icon={icons.retry} onPress={() => void connection.wake()} />}
      </>} />
  )
}
