import { Children, type ReactElement, type ReactNode } from "react"
import type { LucideIcon } from "lucide-react-native"
import { ScrollView, Text, View, type RefreshControlProps } from "react-native"
import { Icon } from "~/ui/icon"

export type ScreenSection = { key: string; title: string; icon?: LucideIcon; body: ReactNode }

export function SectionScroll({ sections, children, after, refreshControl }: { sections: ScreenSection[]; children?: ReactNode; after?: ReactNode; refreshControl?: ReactElement<RefreshControlProps> }) {
  const rows: ReactNode[] = []
  const headers: number[] = []
  const before = Children.toArray(children)
  if (before.length) rows.push(<View key="before" className="gap-3">{before}</View>)
  for (const { key, title, icon, body } of sections) {
    headers.push(rows.length)
    rows.push(<View key={`heading:${key}`} className="flex-row items-center gap-2 bg-background py-2">
      {icon && <Icon icon={icon} />}
      <Text accessibilityRole="header" className="shrink text-lg font-semibold text-foreground">{title}</Text>
    </View>, <View key={`body:${key}`} className="gap-2 pb-3">{body}</View>)
  }
  return <ScrollView className="flex-1 bg-background" contentContainerClassName="px-4 pt-2 pb-12" stickyHeaderIndices={headers} keyboardShouldPersistTaps="handled" refreshControl={refreshControl}>
    {rows}
    {after}
  </ScrollView>
}
