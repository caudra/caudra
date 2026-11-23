import type { ReactNode } from "react"
import { Text } from "react-native"

import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { FADE, MotionView } from "~/ui/motion"

const TONES = {
  info: { icon: icons.notice.info, color: "text-muted-foreground" },
  warning: { icon: icons.notice.warning, color: "text-amber-700 dark:text-amber-400" },
  success: { icon: icons.notice.success, color: "text-emerald-700 dark:text-emerald-400" },
  danger: { icon: icons.notice.error, color: "text-destructive" },
}

/** Spacing for a notice that sits at the top of a screen, under its header. */
export const SCREEN_NOTICE = "mx-3 mt-2"

type Props = { text: string; tone?: keyof typeof TONES; action?: ReactNode; testID?: string; className?: string }

export function Notice({ text, tone = "info", action, testID, className = "" }: Props) {
  const { icon, color } = TONES[tone]
  return <MotionView {...FADE} testID={testID} className={`flex-row flex-wrap items-center gap-2 rounded-md bg-muted px-3 py-1.5 ${className}`}>
    <Icon icon={icon} size="sm" className={color} />
    <Text accessibilityLiveRegion="polite" className="min-w-0 flex-1 text-sm text-foreground">{text}</Text>
    {action}
  </MotionView>
}
