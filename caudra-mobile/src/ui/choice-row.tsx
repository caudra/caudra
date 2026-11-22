import { Pressable, Text } from "react-native"

import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export function ChoiceRow({ label, selected, onPress, testID }: { label: string; selected: boolean; onPress: () => void; testID?: string }) {
  return <Pressable accessibilityRole="radio" accessibilityState={{ checked: selected }} onPress={onPress} testID={testID}
    className="min-h-11 flex-row items-center gap-2 px-2 active:bg-accent">
    <Text className="min-w-0 flex-1 text-sm text-foreground">{label}</Text>
    {selected && <Icon icon={icons.check} size="sm" className="text-primary" />}
  </Pressable>
}
