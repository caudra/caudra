import type { LucideIcon } from "lucide-react-native"
import type { ReactNode } from "react"
import { Pressable, Text, View } from "react-native"

import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const ROW = "min-h-11 flex-1 flex-row items-center gap-3 px-1 py-1"

export type ListRowProps = {
  title: string
  icon: LucideIcon
  pills?: ReactNode
  meta?: string
  aside?: ReactNode
  chevron?: boolean
  /** The row names what shows now, which a check marks. */
  selected?: boolean
  onPress?: () => void
  disabled?: boolean
  testID?: string
  menu?: { label: string; onPress: () => void; testID?: string }
}

export function ListRow({ title, icon, pills, meta, aside, chevron = false, selected, onPress, disabled, testID, menu }: ListRowProps) {
  const content = <>
    <Icon icon={icon} size="sm" className="text-muted-foreground" />
    <View className="min-w-0 flex-1 gap-0.5">
      <View className="flex-row flex-wrap items-center gap-1.5">
        <Text className="shrink text-sm font-medium text-foreground">{title}</Text>
        {pills}
      </View>
      {meta ? <Text numberOfLines={1} className="text-xs text-muted-foreground">{meta}</Text> : null}
    </View>
    {aside ?? (selected ? <Icon icon={icons.check} size="sm" className="text-primary" /> : chevron && <Icon icon={icons.forward} size="sm" className="text-muted-foreground" />)}
  </>
  return <View className="flex-row items-center">
    {onPress ? <Pressable testID={testID} accessibilityRole="button" accessibilityState={{ disabled, selected }} disabled={disabled} onPress={onPress}
      className={`${ROW} ${disabled ? "opacity-50" : "active:bg-accent"}`}>{content}</Pressable>
      : <View testID={testID} className={ROW}>{content}</View>}
    {menu && <IconButton icon={icons.more} {...menu} />}
  </View>
}
