import type { LucideIcon } from "lucide-react-native"
import type { ReactNode } from "react"
import { ActivityIndicator, Pressable, Text, View } from "react-native"

import type { Tone } from "~/settings/summary"
import { useBottomInset } from "~/ui/bottom-inset"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { KeyboardScroll } from "~/ui/keyboard-scroll"
import { Switch } from "~/ui/switch"

const KEYBOARD_GAP_PX = 16
const SUMMARY_LINES = 3
const SUMMARY_TONES: Record<Tone, string> = { muted: "text-muted-foreground", warning: "text-amber-700 dark:text-amber-400" }
const ROW = "min-h-14 flex-row items-center gap-3 px-4 py-3"

export function SettingsScroll({ children }: { children: ReactNode }) {
  return (
    <KeyboardScroll className="flex-1 bg-background" contentContainerClassName="gap-5 px-4 pb-4 pt-2" contentContainerStyle={useBottomInset()}
      keyboardShouldPersistTaps="handled" bottomOffset={KEYBOARD_GAP_PX}>
      {children}
    </KeyboardScroll>
  )
}

/** A titled card of rows, with a note under it. */
export function SettingsGroup({ title, footer, children }: { title: string; footer?: string; children: ReactNode }) {
  return (
    <View className="gap-1.5">
      <Text accessibilityRole="header" className="px-1 text-sm font-semibold text-primary">{title}</Text>
      <View className="overflow-hidden rounded-lg border border-border">{children}</View>
      {footer && <Text className="px-1 text-xs text-muted-foreground">{footer}</Text>}
    </View>
  )
}

/** Content in a group that is not a row, padded as rows are. */
export function SettingsBlock({ children }: { children: ReactNode }) {
  return <View className="gap-3 px-4 py-3">{children}</View>
}

type RowProps = {
  icon: LucideIcon
  title: string
  summary?: string
  tone?: Tone
  /** The row opens a page, which a chevron marks, rather than acting in place. */
  chevron?: boolean
  danger?: boolean
  busy?: boolean
  onPress: () => void
  testID?: string
}

/** A row TalkBack reads as one button: its title, then what it holds now. */
export function SettingsRow({ icon, title, summary, tone = "muted", chevron = true, danger = false, busy = false, onPress, testID }: RowProps) {
  return (
    <Pressable testID={testID} accessibilityRole="button" accessibilityState={{ busy, disabled: busy }} disabled={busy} onPress={onPress}
      className={`${ROW} active:bg-accent`}>
      <Icon icon={icon} size="sm" className={danger ? "text-destructive" : "text-muted-foreground"} />
      <View className="min-w-0 flex-1 gap-0.5">
        <Text className={`text-base ${danger ? "text-destructive" : "text-foreground"}`}>{title}</Text>
        {summary ? <Text numberOfLines={SUMMARY_LINES} className={`text-sm ${SUMMARY_TONES[tone]}`}>{summary}</Text> : null}
      </View>
      {busy ? <ActivityIndicator /> : chevron && <Icon icon={icons.forward} size="sm" className="text-muted-foreground" />}
    </Pressable>
  )
}

type SwitchProps = { testID: string; label: string; detail?: string; value: boolean; disabled?: boolean; onChange: (value: boolean) => void }

/** A switch whose whole row toggles it. TalkBack reads the switch alone, with the detail as its hint. */
export function SettingSwitch({ testID, label, detail, value, disabled = false, onChange }: SwitchProps) {
  return (
    <Pressable accessible={false} disabled={disabled} onPress={() => onChange(!value)} className={`${ROW} ${disabled ? "" : "active:bg-accent"}`}>
      <View className="min-w-0 flex-1 gap-0.5" importantForAccessibility="no-hide-descendants" accessibilityElementsHidden>
        <Text className={`text-base text-foreground ${disabled ? "opacity-50" : ""}`}>{label}</Text>
        {detail ? <Text className="text-sm text-muted-foreground">{detail}</Text> : null}
      </View>
      <Switch testID={testID} accessibilityLabel={label} accessibilityHint={detail} value={value} disabled={disabled} onValueChange={onChange} />
    </Pressable>
  )
}
