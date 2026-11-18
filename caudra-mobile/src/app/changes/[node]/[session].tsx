import { useContext, useEffect, useMemo } from "react"
import { Text, View } from "react-native"
import { Stack, useLocalSearchParams } from "expo-router"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { CHANGES_FEATURE } from "@/acp/changes"
import { NO_TURNS } from "@/chat/turns"
import { errorMessage } from "@/lib/error-message"
import { sessionFeatures, StoreContext, useApp } from "@/store"
import ChangesDom from "~/dom/changes"
import { useDark } from "~/dom/use-dark"
import { ServerScreen } from "~/servers/server-screen"
import { changeSections } from "~/workbench/changes"
import { openSessionFile } from "~/workbench/open-file"

const TITLE = "Changes"
const UNSUPPORTED = "This server does not keep the files a session changed."
const EMPTY_TRANSCRIPT = { entities: {}, turns: NO_TURNS }
const DOM_STYLE = { style: { flex: 1 } }

function SessionChanges({ sessionId }: { sessionId: string }) {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(CHANGES_FEATURE))
  const changes = useApp((state) => state.turnChanges[sessionId])
  const transcript = useApp((state) => state.sessions[sessionId]) ?? EMPTY_TRANSCRIPT
  const loadChanges = useApp((state) => state.loadChanges)
  const changeDiff = useApp((state) => state.changeDiff)
  const store = useContext(StoreContext)
  const dark = useDark()
  const insets = useSafeAreaInsets()
  const sections = useMemo(() => changeSections(Object.values(changes?.turns ?? {}), transcript), [changes, transcript])

  useEffect(() => {
    if (supported) void loadChanges(sessionId)
  }, [supported, loadChanges, sessionId])

  if (!supported) return <Text className="p-4 text-sm text-muted-foreground">{UNSUPPORTED}</Text>
  return (
    <View testID="changes-screen" className="flex-1 bg-background" style={{ paddingBottom: insets.bottom }}>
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
