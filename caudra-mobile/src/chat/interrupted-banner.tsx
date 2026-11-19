import { Text, View } from "react-native"

import type { Interrupted } from "@/acp/meta"
import { interruptedDetail, interruptedTitle } from "@/chat/interrupted"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

/** Says what a restart cut off in the session, until a turn starts. */
export function InterruptedBanner({ interrupted }: { interrupted: Interrupted }) {
  return (
    <View testID="interrupted-banner" className="flex-row gap-3 rounded-md border border-border px-3 py-2">
      <Icon icon={icons.interrupted} size="sm" />
      <View className="min-w-0 flex-1 gap-1">
        <Text className="text-sm font-medium text-foreground">{interruptedTitle(interrupted)}</Text>
        <Text className="text-sm text-muted-foreground">{interruptedDetail(interrupted)}</Text>
      </View>
    </View>
  )
}
