import { View } from "react-native"

export function QuotaBar({ percent }: { percent: number }) {
  return <View className="h-1.5 overflow-hidden rounded-full bg-muted">
    <View className="h-full rounded-full bg-primary" style={{ width: `${percent}%` }} />
  </View>
}
