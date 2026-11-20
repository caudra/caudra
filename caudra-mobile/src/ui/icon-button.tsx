import ChevronDownIcon from "lucide-react-native/icons/chevron-down"
import { Pressable, Text } from "react-native"

import { Icon, type IconProps } from "~/ui/icon"

const BUTTON = "min-h-[44px] min-w-[44px] flex-row items-center justify-center rounded-md"
const CHIP = "max-w-60 gap-1.5 border border-border px-3 py-1"
/** A chip's label wraps rather than cut off the end that tells two long names apart. */
const CHIP_LINES = 3

type IconButtonProps = Pick<IconProps, "icon" | "size" | "testID"> & {
  label: string
  hint?: string
  onPress: () => void
  disabled?: boolean
  selected?: boolean
  chipLabel?: string
  chevron?: boolean
}

export function IconButton({ icon, size, label, hint, onPress, disabled = false, selected, chipLabel, chevron, testID }: IconButtonProps) {
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityHint={hint}
      accessibilityState={{ disabled, selected }}
      disabled={disabled}
      onPress={onPress}
      className={`${BUTTON} ${chipLabel ? CHIP : ""} ${disabled ? "opacity-50" : "active:bg-accent"}`}
    >
      <Icon icon={icon} size={size} />
      {chipLabel && <Text numberOfLines={CHIP_LINES} className="shrink text-sm font-medium text-foreground">{chipLabel}</Text>}
      {chevron && <Icon icon={ChevronDownIcon} size="sm" className="text-muted-foreground" />}
    </Pressable>
  )
}
