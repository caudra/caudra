import type { ReactNode } from "react"
import { Pressable, Text, View } from "react-native"

import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

type Props = { label: string; detail?: string; selected: boolean; disabled?: boolean; onPress: () => void; testID?: string; children?: ReactNode }

export function ChoiceRow({ label, detail, selected, disabled = false, onPress, testID, children }: Props) {
  return <Pressable accessibilityRole="radio" accessibilityState={{ checked: selected, disabled }} disabled={disabled} onPress={onPress} testID={testID}
    className={`min-h-11 flex-row items-center gap-2 px-2 ${disabled ? "opacity-50" : "active:bg-accent"}`}>
    <View className="min-w-0 flex-1 py-1">
      <Text numberOfLines={1} className="text-sm text-foreground">{label}</Text>
      {detail ? <Text numberOfLines={1} className="text-xs text-muted-foreground">{detail}</Text> : null}
      {children}
    </View>
    {selected && <Icon icon={icons.check} size="sm" className="text-primary" />}
  </Pressable>
}
