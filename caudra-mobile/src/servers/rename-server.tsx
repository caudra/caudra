import { useState } from "react"
import { TextInput, View } from "react-native"

import { SAVE_LABEL } from "@/sessions/rename"
import { BottomSheet, SheetButton, SheetTitle } from "~/asks/controls"
import type { ServerRecord } from "~/servers/registry"
import { serverName } from "~/servers/server-name"
import { icons } from "~/ui/icons"

export const RENAME_SERVER = "Rename server"
export const RENAME_ACTION = "Rename…"
export const SERVER_NAME_LABEL = "Server name"
export const USE_HOST_NAME = "Use host name"
const MAX_LABEL_LENGTH = 64

/** Names `server` on this phone, or with `null` goes back to the name its machine reports. */
export function RenameServer({ server, onRename, onClose }: { server: ServerRecord; onRename: (label: string | null) => void; onClose: () => void }) {
  const [name, setName] = useState(() => serverName(server))
  const text = name.trim()
  const saveable = text !== "" && text !== serverName(server)

  function finish(label: string | null) {
    onRename(label)
    onClose()
  }

  return (
    <BottomSheet testID={`rename-server-${server.id}`} visible onClose={onClose} header={<SheetTitle icon={icons.rename}>{RENAME_SERVER}</SheetTitle>}>
      <View className="gap-3">
        <TextInput
          autoFocus
          testID="server-name-input"
          placeholderTextColorClassName="accent-muted-foreground"
          accessibilityLabel={SERVER_NAME_LABEL}
          value={name}
          maxLength={MAX_LABEL_LENGTH}
          onChangeText={setName}
          onSubmitEditing={() => saveable && finish(text)}
          className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
        />
        <View className="flex-row flex-wrap gap-2">
          <SheetButton testID="server-name-save" tone="primary" label={SAVE_LABEL} disabled={!saveable} onPress={() => finish(text)} />
          {server.label !== undefined && <SheetButton testID="server-name-reset" label={USE_HOST_NAME} onPress={() => finish(null)} />}
        </View>
      </View>
    </BottomSheet>
  )
}
