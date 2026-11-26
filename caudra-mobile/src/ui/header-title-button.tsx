import type { ReactNode } from "react"
import { Pressable, Text, View, type ColorValue } from "react-native"

import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

/** Reaches the 44-point touch target from the subtitle's short line. */
const SUBTITLE_SLOP = { top: 8, bottom: 8 }

export interface HeaderSubtitle {
  text: string
  label: string
  testID: string
  onPress: () => void
}

function colorOf(tint: ColorValue | undefined): string | undefined {
  return typeof tint === "string" ? tint : undefined
}

/** A second, smaller line under a header's title, which does something of its own when tapped. */
function Subtitle({ subtitle, tint }: { subtitle: HeaderSubtitle; tint: string | undefined }) {
  return (
    <Pressable testID={subtitle.testID} accessibilityRole="button" accessibilityLabel={`${subtitle.label}: ${subtitle.text}`} hitSlop={SUBTITLE_SLOP} onPress={subtitle.onPress} className="self-start px-1">
      <Text numberOfLines={1} style={{ color: tint }} className="text-xs opacity-70">{subtitle.text}</Text>
    </Pressable>
  )
}

function Stacked({ subtitle, tint, children }: { subtitle: HeaderSubtitle | undefined; tint: string | undefined; children: ReactNode }) {
  if (subtitle === undefined) return children
  return (
    <View className="shrink">
      {children}
      <Subtitle subtitle={subtitle} tint={tint} />
    </View>
  )
}

/** A header's title that opens a menu, with a chevron to say so, drawn in the header's `tint`, and an optional subtitle under it. */
export function HeaderTitleButton({ title, label, tint, testID, onPress, subtitle }: { title: string | undefined; label: string; tint: ColorValue | undefined; testID: string; onPress: () => void; subtitle?: HeaderSubtitle }) {
  const color = colorOf(tint)
  return (
    <Stacked subtitle={subtitle} tint={color}>
      <Pressable testID={testID} accessibilityRole="button" accessibilityLabel={title ? `${label}: ${title}` : label} onPress={onPress}
        className={`${subtitle ? "" : "min-h-11 "}shrink flex-row items-center gap-1 px-1`}>
        <Text numberOfLines={1} style={{ color }} className="shrink text-lg font-semibold">{title}</Text>
        <Icon icon={icons.down} size="sm" tint={color} />
      </Pressable>
    </Stacked>
  )
}

/** A header's plain title, drawn in the header's `tint`, with an optional subtitle under it. */
export function HeaderTitle({ title, tint, subtitle }: { title: string; tint: ColorValue | undefined; subtitle?: HeaderSubtitle }) {
  const color = colorOf(tint)
  return (
    <Stacked subtitle={subtitle} tint={color}>
      <Text accessibilityRole="header" numberOfLines={1} style={{ color }} className="shrink px-1 text-lg font-semibold">{title}</Text>
    </Stacked>
  )
}
