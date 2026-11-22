import { Children, type ReactElement, type ReactNode } from "react"
import type { LucideIcon } from "lucide-react-native"
import { Text, View, type RefreshControlProps } from "react-native"
import { useBottomInset } from "~/ui/bottom-inset"
import { Icon } from "~/ui/icon"
import { KeyboardScroll } from "~/ui/keyboard-scroll"

const KEYBOARD_GAP_PX = 16

export type ScreenSection = { key: string; title: string; icon?: LucideIcon; body: ReactNode }

export function SectionScroll({ sections, children, after, refreshControl }: { sections: ScreenSection[]; children?: ReactNode; after?: ReactNode; refreshControl?: ReactElement<RefreshControlProps> }) {
  const bottomInset = useBottomInset()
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
  return <KeyboardScroll className="flex-1 bg-background" contentContainerClassName="px-4 pt-2" contentContainerStyle={bottomInset} stickyHeaderIndices={headers}
    keyboardShouldPersistTaps="handled" bottomOffset={KEYBOARD_GAP_PX} refreshControl={refreshControl}>
    {rows}
    {after}
  </KeyboardScroll>
}
