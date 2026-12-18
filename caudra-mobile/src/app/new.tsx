import { View } from "react-native"
import { Stack, useLocalSearchParams } from "expo-router"
import { useHeaderHeight } from "expo-router/react-navigation"
import { KeyboardAvoidingView } from "react-native-keyboard-controller"
import { useSafeAreaInsets } from "react-native-safe-area-context"

import { newSessionLink, type LinkParams } from "@/navigation/prompt-link"
import { handedOff } from "~/intents/handoff"
import { handoffOf } from "~/navigation/routes"
import { ConnectionNote } from "~/servers/connection-note"
import { ServerScreen } from "~/servers/server-screen"
import { NEW_SESSION, NewSession, type NewSessionStart } from "~/sessions/new-session"

/** What the screen was opened with: a prompt link's prompt, node and project, a share's draft, or a card or issue to hand over. */
function opening(params: LinkParams): NewSessionStart {
  const { prompt, node, project } = newSessionLink(params)
  const share = typeof params.share === "string" ? handedOff(params.share) : undefined
  const projectId = typeof params.projectId === "string" ? params.projectId : undefined
  const checkout = typeof params.checkout === "string" && projectId ? params.checkout : undefined
  const handoff = handoffOf(params)
  const fresh = handoff?.kind === "card" && params.fresh === "1"
  return { draft: share ?? { text: prompt, attachments: [] }, node, project, projectId, checkout, handoff, fresh, ...(share === undefined ? {} : { share: true }) }
}

export default function NewSessionScreen() {
  const params = useLocalSearchParams()
  const header = useHeaderHeight()
  const insets = useSafeAreaInsets()
  return (
    <ServerScreen>
      {(connection) => (
        <KeyboardAvoidingView behavior="padding" keyboardVerticalOffset={header - insets.bottom} style={{ flex: 1 }}>
          <View className="flex-1 bg-background">
            <Stack.Screen options={{ title: NEW_SESSION }} />
            <ConnectionNote connection={connection} />
            <NewSession key={JSON.stringify(params)} start={opening(params)} />
          </View>
        </KeyboardAvoidingView>
      )}
    </ServerScreen>
  )
}
