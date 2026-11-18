import { Pressable, Text, type ColorValue } from "react-native"

const DISABLED_OPACITY = 0.4
const HIT_SLOP = 8

/** A text button in the native header, drawn in the header's tint since the header ignores the app's theme. */
export function HeaderAction({
  label,
  testID,
  tint,
  disabled = false,
  onPress,
}: {
  label: string
  testID: string
  tint: ColorValue | undefined
  disabled?: boolean
  onPress: () => void
}) {
  return (
    <Pressable testID={testID} accessibilityRole="button" disabled={disabled} onPress={onPress} hitSlop={HIT_SLOP} className="min-h-11 justify-center px-2">
      <Text style={{ color: tint, opacity: disabled ? DISABLED_OPACITY : 1 }} className="text-base font-medium">
        {label}
      </Text>
    </Pressable>
  )
}
