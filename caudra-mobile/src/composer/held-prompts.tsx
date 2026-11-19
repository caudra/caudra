import type { LucideIcon } from "lucide-react-native"
import { Pressable, Text, View } from "react-native"

import { CANCEL_HELD, EDIT_HELD, MAY_HAVE_BEEN_SENT, RESEND_HELD, useHeldPrompts } from "@/headless/held-prompts"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

function HeldAction({ label, icon, onPress, testID }: { label: string; icon: LucideIcon; onPress: () => void; testID: string }) {
  return (
    <Pressable testID={testID} accessibilityRole="button" accessibilityLabel={label} onPress={onPress} className="min-h-11 flex-row items-center gap-1 px-2">
      <Icon icon={icon} size="sm" className="text-primary" />
      <Text className="text-sm text-primary">{label}</Text>
    </Pressable>
  )
}

/** The prompts that wait to go out, each with Edit and Cancel, or Resend and
 * Cancel for one that may have reached its session already. */
export function HeldPrompts({ sessionId }: { sessionId: string }) {
  const { entries, status, unsure, error, edit, cancel, resend } = useHeldPrompts(sessionId)
  if (entries.length === 0) return null
  return (
    <View testID="held-prompts" className="gap-1">
      {error !== null && <Text testID="held-error" accessibilityRole="alert" className="text-xs text-destructive">{error}</Text>}
      {entries.map((entry) => {
        const waits = unsure(entry)
        return (
          <View key={entry.messageId} className="flex-row items-center gap-1 rounded-md border border-dashed border-border px-3">
            <View className="flex-1 py-1">
              <Text numberOfLines={1} className="text-sm text-foreground">{entry.text}</Text>
              <Text testID="held-status" accessibilityRole="text" className="text-xs text-muted-foreground">{waits ? MAY_HAVE_BEEN_SENT : status}</Text>
            </View>
            {waits
              ? <HeldAction testID="held-resend" icon={icons.refresh} label={RESEND_HELD} onPress={() => resend(entry.messageId)} />
              : <HeldAction testID="held-edit" icon={icons.edit} label={EDIT_HELD} onPress={() => edit(entry.messageId)} />}
            <HeldAction testID="held-cancel" icon={icons.deny} label={CANCEL_HELD} onPress={() => cancel(entry.messageId)} />
          </View>
        )
      })}
    </View>
  )
}
