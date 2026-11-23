import { useContext } from "react"
import { Pressable, Text } from "react-native"

import { callFile } from "@/chat/tools/model"
import type { ToolCallState } from "@/chat/types"
import { StoreContext } from "@/store"
import { MediaScopeContext } from "~/chat/media"
import { openSessionFile } from "~/workbench/open-file"

export const OPEN_FILE = "Open in editor"

/** Opens the file a read or edit call names in the editor. */
export function OpenFileAction({ call }: { call: Pick<ToolCallState, "kind" | "rawInput"> }) {
  const scope = useContext(MediaScopeContext)
  const store = useContext(StoreContext)
  const path = callFile(call)
  if (scope === null || store === null || path === null) return null
  return (
    <Pressable testID="tool-open-file" accessibilityRole="link" onPress={() => void openSessionFile(store, scope.session, path)} className="ml-5 min-h-11 justify-center self-start">
      <Text className="text-sm text-foreground underline">{OPEN_FILE}</Text>
    </Pressable>
  )
}
