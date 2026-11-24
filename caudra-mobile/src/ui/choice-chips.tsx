import { Pressable, Text, View } from "react-native"

import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

/** One choice of a few, as a row of chips that a check marks. Each chip's test ID is `testID` and its value. */
export function ChoiceChips<Value extends string>({ label, options, chosen, onChoose, testID }: {
  label: string
  options: readonly { value: Value; label: string }[]
  chosen: Value
  onChoose: (value: Value) => void
  testID?: string
}) {
  return (
    <View accessibilityRole="radiogroup" accessibilityLabel={label} className="flex-row flex-wrap gap-2">
      {options.map((option) => (
        <Pressable
          key={option.value}
          testID={testID && `${testID}-${option.value}`}
          accessibilityRole="radio"
          accessibilityState={{ checked: chosen === option.value }}
          onPress={() => onChoose(option.value)}
          className={`min-h-11 flex-row items-center gap-1.5 rounded-full border px-3 ${chosen === option.value ? "border-primary bg-accent" : "border-border"}`}
        >
          {chosen === option.value && <Icon icon={icons.check} size="sm" className="text-primary" />}
          <Text className="text-sm text-foreground">{option.label}</Text>
        </Pressable>
      ))}
    </View>
  )
}
