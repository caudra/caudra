import type { LucideIcon } from "lucide-react-native"
import { Pressable, Text, type ColorValue } from "react-native"

import { Icon } from "~/ui/icon"

const DISABLED_OPACITY = 0.4
const HIT_SLOP = 8

/** A button in the native header, drawn in the header's tint since the header
 * ignores the app's theme: its `icon` where it has one, else its label. */
export function HeaderAction({
  label,
  icon,
  testID,
  tint,
  disabled = false,
  onPress,
}: {
  label: string
  icon?: LucideIcon
  testID: string
  tint: ColorValue | undefined
  disabled?: boolean
  onPress: () => void
}) {
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityState={{ disabled }}
      disabled={disabled}
      onPress={onPress}
      hitSlop={HIT_SLOP}
      style={{ opacity: disabled ? DISABLED_OPACITY : 1 }}
      className="min-h-11 min-w-11 items-center justify-center px-2"
    >
      {icon ? (
        <Icon icon={icon} tint={typeof tint === "string" ? tint : undefined} />
      ) : (
        <Text style={{ color: tint }} className="text-base font-medium">
          {label}
        </Text>
      )}
    </Pressable>
  )
}
