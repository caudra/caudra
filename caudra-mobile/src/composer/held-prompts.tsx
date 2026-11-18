import { Pressable, Text, View } from "react-native"

import { CANCEL_HELD, EDIT_HELD, useHeldPrompts } from "@/headless/held-prompts"

function HeldAction({ label, onPress, testID }: { label: string; onPress: () => void; testID: string }) {
  return (
    <Pressable testID={testID} accessibilityRole="button" accessibilityLabel={label} onPress={onPress} className="min-h-11 justify-center px-2">
      <Text className="text-sm text-primary">{label}</Text>
    </Pressable>
  )
}

/** The prompts that wait to go out, each with Edit and Cancel. */
export function HeldPrompts({ sessionId }: { sessionId: string }) {
  const { entries, status, edit, cancel } = useHeldPrompts(sessionId)
  if (entries.length === 0) return null
  return (
    <View testID="held-prompts" className="gap-1">
      {entries.map((entry) => (
        <View key={entry.messageId} className="flex-row items-center gap-1 rounded-md border border-dashed border-border px-3">
          <View className="flex-1 py-1">
            <Text numberOfLines={1} className="text-sm text-foreground">{entry.text}</Text>
            <Text testID="held-status" accessibilityRole="text" className="text-xs text-muted-foreground">{status}</Text>
          </View>
          <HeldAction testID="held-edit" label={EDIT_HELD} onPress={() => edit(entry.messageId)} />
          <HeldAction testID="held-cancel" label={CANCEL_HELD} onPress={() => cancel(entry.messageId)} />
        </View>
      ))}
    </View>
  )
}
