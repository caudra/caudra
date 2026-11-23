import { Text, View } from "react-native"

export function DetailRow({ label, value }: { label: string; value: string }) {
  return <View className="flex-row flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
    <Text className="text-sm text-muted-foreground">{label}</Text>
    <Text selectable className="shrink text-sm text-foreground">{value}</Text>
  </View>
}
