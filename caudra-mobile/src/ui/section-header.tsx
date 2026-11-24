import { Pressable, Text, View } from "react-native"

const HIT_SLOP = 12

/** A list section's heading, with an optional link to more at its end. */
export function SectionHeader({ label, more }: { label: string; more?: { label: string; testID: string; onPress: () => void } }) {
  return (
    <View className="flex-row items-center justify-between border-b border-border bg-muted px-4 py-1">
      <Text accessibilityRole="header" className="text-xs font-medium text-muted-foreground">
        {label}
      </Text>
      {more && (
        <Pressable testID={more.testID} accessibilityRole="link" hitSlop={HIT_SLOP} onPress={more.onPress}>
          <Text className="text-xs font-medium text-primary">{more.label}</Text>
        </Pressable>
      )}
    </View>
  )
}
