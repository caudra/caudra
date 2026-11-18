import { Pressable, Text, View } from "react-native"

import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

const TRY_AGAIN = "Try again"

/** Why the chat did not load, with a way to open it again. */
export function LoadFailure({ failure, sessionId, node }: { failure: string; sessionId: string; node: NodeId }) {
  const open = useApp((state) => state.open)
  return (
    <View testID="chat-failure" className="gap-2 border-b border-border bg-muted px-4 py-2">
      <Text className="text-sm text-destructive">{failure}</Text>
      <Pressable testID="chat-retry" onPress={() => open({ id: sessionId, title: null, cwd: null, node })}>
        <Text className="text-primary">{TRY_AGAIN}</Text>
      </Pressable>
    </View>
  )
}
