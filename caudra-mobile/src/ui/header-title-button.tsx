import { Pressable, Text, type ColorValue } from "react-native"

import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

/** A header's title that opens a menu, with a chevron to say so, drawn in the header's `tint`. */
export function HeaderTitleButton({ title, label, tint, testID, onPress }: { title: string | undefined; label: string; tint: ColorValue | undefined; testID: string; onPress: () => void }) {
  const color = typeof tint === "string" ? tint : undefined
  return (
    <Pressable testID={testID} accessibilityRole="button" accessibilityLabel={title ? `${label}: ${title}` : label} onPress={onPress} className="min-h-11 shrink flex-row items-center gap-1 px-1">
      <Text numberOfLines={1} style={{ color }} className="shrink text-lg font-semibold">{title}</Text>
      <Icon icon={icons.down} size="sm" tint={color} />
    </Pressable>
  )
}
