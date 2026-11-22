import type { LucideIcon } from "lucide-react-native"
import type { ReactNode } from "react"
import { Text, View } from "react-native"

import { Icon } from "~/ui/icon"

export function EmptyState({ icon, text, action, testID }: { icon: LucideIcon; text: string; action?: ReactNode; testID?: string }) {
  return <View testID={testID} className="items-center gap-2 p-4">
    <Icon icon={icon} size="lg" className="text-muted-foreground" />
    <Text className="text-center text-sm text-muted-foreground">{text}</Text>
    {action}
  </View>
}
