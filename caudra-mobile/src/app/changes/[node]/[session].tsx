import { useCallback, useContext, useEffect, useMemo, useState } from "react"
import { View } from "react-native"
import { Stack, useLocalSearchParams } from "expo-router"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { CHANGES_FEATURE } from "@/acp/changes"
import { NO_TURNS } from "@/chat/turns"
import { featureNotice } from "@/connection/compatibility"
import { errorMessage } from "@/lib/error-message"
import { chatOpenFor, sessionFeatures, StoreContext, useApp } from "@/store"
import ChangesDom from "~/dom/changes"
import { useDark } from "~/dom/use-dark"
import { ServerScreen } from "~/servers/server-screen"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import { Notice, SCREEN_NOTICE } from "~/ui/notice"
import { changeSections } from "~/workbench/changes"
import { openSessionFile } from "~/workbench/open-file"

const TITLE = "Changes"
const WAITING = "Waiting for the session to connect."
const RETRY = "Retry"
const EMPTY_TRANSCRIPT = { entities: {}, turns: NO_TURNS }
const DOM_STYLE = { style: { flex: 1 } }

function SessionChanges({ sessionId }: { sessionId: string }) {
  const missing = useApp((state) => featureNotice(sessionFeatures(state, sessionId), CHANGES_FEATURE, "session changes"))
  const connected = useApp((state) => chatOpenFor(state, sessionId))
  const changes = useApp((state) => state.turnChanges[sessionId])
  const transcript = useApp((state) => state.sessions[sessionId]) ?? EMPTY_TRANSCRIPT
  const loadChanges = useApp((state) => state.loadChanges)
  const changeDiff = useApp((state) => state.changeDiff)
  const store = useContext(StoreContext)
  const dark = useDark()
  const insets = useSafeAreaInsets()
  const sections = useMemo(() => changeSections(Object.values(changes?.turns ?? {}), transcript), [changes, transcript])
  const [failure, setFailure] = useState<string | null>(null)
  const load = useCallback(() => void loadChanges(sessionId).then(setFailure), [loadChanges, sessionId])

  useEffect(() => {
    if (!missing) load()
  }, [missing, load])

  if (missing) return <Notice className={SCREEN_NOTICE} tone={connected ? "warning" : "info"} text={connected ? missing : WAITING} />
  return (
    <View testID="changes-screen" className="flex-1 bg-background" style={{ paddingBottom: insets.bottom }}>
      {failure && <Notice testID="changes-failed" className={SCREEN_NOTICE} tone="danger" text={failure} action={<Button label={RETRY} icon={icons.retry} tone="ghost" onPress={load} />} />}
      <ChangesDom
        sections={sections}
        complete={changes?.complete ?? false}
        dark={dark}
        loadDiff={async (messageId, path) => {
          try {
            return await changeDiff(sessionId, messageId, path)
          } catch (error) {
            return errorMessage(error)
          }
        }}
        openFile={async (path) => {
          if (store !== null) await openSessionFile(store, sessionId, path)
        }}
        dom={DOM_STYLE}
      />
    </View>
  )
}

export default function ChangesRoute() {
  const { session } = useLocalSearchParams<{ session: string }>()
  return (
    <ServerScreen>
      {() => (
        <>
          <Stack.Screen options={{ title: TITLE }} />
          <SessionChanges sessionId={session} />
        </>
      )}
    </ServerScreen>
  )
}
