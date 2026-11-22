import type { ReactNode } from "react"
import { Text, View } from "react-native"

import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const TONES = {
  info: { icon: icons.notice.info, color: "text-muted-foreground" },
  warning: { icon: icons.notice.warning, color: "text-amber-700 dark:text-amber-400" },
  danger: { icon: icons.notice.error, color: "text-destructive" },
}

export function Notice({ text, tone = "info", action, testID }: { text: string; tone?: keyof typeof TONES; action?: ReactNode; testID?: string }) {
  const { icon, color } = TONES[tone]
  return <View testID={testID} className="flex-row flex-wrap items-center gap-2 rounded-md bg-muted px-3 py-1.5">
    <Icon icon={icon} size="sm" className={color} />
    <Text accessibilityLiveRegion="polite" className="min-w-0 flex-1 text-sm text-foreground">{text}</Text>
    {action}
  </View>
}
