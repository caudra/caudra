import type { LucideIcon } from "lucide-react-native"
import { ActivityIndicator, Pressable, Text } from "react-native"

import { Icon } from "~/ui/icon"

const BUTTON_CLASSES = {
  primary: "bg-primary",
  outline: "border border-border",
  ghost: "",
  destructive: "bg-destructive",
}
export type Tone = keyof typeof BUTTON_CLASSES
const LABEL_CLASSES: Record<Tone, string> = {
  primary: "text-primary-foreground",
  outline: "text-foreground",
  ghost: "text-foreground",
  destructive: "text-white",
}

type Props = { label: string; icon?: LucideIcon; onPress: () => void; tone?: Tone; disabled?: boolean; busy?: boolean; testID?: string }

export function Button({ label, icon, onPress, tone = "outline", disabled = false, busy = false, testID }: Props) {
  return (
    <Pressable testID={testID} accessibilityRole="button" accessibilityLabel={label} accessibilityState={{ disabled: disabled || busy, busy }}
      disabled={disabled || busy} onPress={onPress}
      className={`min-h-11 flex-row items-center justify-center gap-1.5 rounded-md px-4 ${BUTTON_CLASSES[tone]} ${disabled ? "opacity-50" : ""}`}>
      {busy ? <ActivityIndicator /> : icon && <Icon icon={icon} size="sm" className={LABEL_CLASSES[tone]} />}
      <Text className={`shrink text-sm font-medium ${LABEL_CLASSES[tone]}`}>{label}</Text>
    </Pressable>
  )
}
