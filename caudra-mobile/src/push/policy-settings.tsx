import { useEffect, useState } from "react"
import { Platform, Text, TextInput, View } from "react-native"
import { useStore } from "zustand"

import { useControl } from "@/headless/use-control"
import { COMPLETIONS, COMPLETIONS_DETAILS, COMPLETIONS_LABELS, deviceTimeZone, formatClock, parseClock, type NotificationPolicy } from "@/push/policy"
import type { AppStore } from "@/store"
import { OptionRow, SaidLine, SheetButton } from "~/asks/controls"
import { settingsUnknown, TRY_AGAIN } from "~/push/session-notifications"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { Switch } from "~/ui/switch"

export const QUIET_HOURS = "Quiet hours"
const QUIET_HOURS_DETAIL = "Only permission requests, questions, and plans ready for review come through. Finished turns and errors wait for one summary when quiet hours end."
export const FROM = "From"
export const UNTIL = "Until"
export const SAVE_HOURS = "Save hours"
export const FINISHED_TURNS = "Finished turns"
export const NOT_A_SPAN = "Enter two different times, such as 22:00 and 07:00."
const SAVED = "Saved."
const DEFAULT_START = 22 * 60
const DEFAULT_END = 7 * 60
/** iOS shows every alert with sound until the app learns to mark one quiet there. */
const OFFERED = Platform.OS === "ios" ? COMPLETIONS.filter((completions) => completions !== "silent") : COMPLETIONS

function ClockField({ label, value, onChange, testID }: { label: string; value: string; onChange: (text: string) => void; testID: string }) {
  return (
    <View className="flex-1 gap-1">
      <Text className="text-sm text-muted-foreground">{label}</Text>
      <TextInput
        testID={testID}
        accessibilityLabel={label}
        value={value}
        onChangeText={onChange}
        keyboardType="numbers-and-punctuation"
        placeholderTextColorClassName="accent-muted-foreground"
        className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
      />
    </View>
  )
}

/** This device's quiet hours and how finished turns reach it, kept on the server of `store`. */
function PolicyForm({ store, policy }: { store: AppStore; policy: NotificationPolicy }) {
  const quiet = policy.quietHours
  const [start, setStart] = useState(formatClock(quiet?.start ?? DEFAULT_START))
  const [end, setEnd] = useState(formatClock(quiet?.end ?? DEFAULT_END))
  const { said, pending, run } = useControl()
  const from = parseClock(start)
  const until = parseClock(end)
  const span = from !== null && until !== null && from !== until ? { start: from, end: until, timeZone: deviceTimeZone() } : null

  const save = (next: NotificationPolicy) =>
    void run(async () => {
      await store.getState().setNotificationPolicy(next)
      return SAVED
    })

  return (
    <View className="gap-3">
      <View className="flex-row items-center justify-between gap-4">
        <View className="flex-row items-center gap-2">
          <Icon icon={icons.quietHours} size="sm" className="text-foreground" />
          <Text className="text-foreground">{QUIET_HOURS}</Text>
        </View>
        <Switch testID="quiet-hours" accessibilityLabel={QUIET_HOURS} value={quiet !== null} disabled={pending || (quiet === null && span === null)} onValueChange={(on) => save({ ...policy, quietHours: on ? span : null })} />
      </View>
      <Text className="text-sm text-muted-foreground">{QUIET_HOURS_DETAIL}</Text>
      <View className="flex-row gap-3">
        <ClockField testID="quiet-from" label={FROM} value={start} onChange={setStart} />
        <ClockField testID="quiet-until" label={UNTIL} value={end} onChange={setEnd} />
      </View>
      {span === null && <Text className="text-xs text-destructive">{NOT_A_SPAN}</Text>}
      {quiet !== null && <SheetButton testID="quiet-save" icon={icons.quietHours} label={SAVE_HOURS} disabled={pending || span === null} onPress={() => save({ ...policy, quietHours: span })} />}
      <Text className="text-foreground">{FINISHED_TURNS}</Text>
      <View accessibilityRole="radiogroup">
        {OFFERED.map((completions) => (
          <OptionRow key={completions} label={COMPLETIONS_LABELS[completions]} description={COMPLETIONS_DETAILS[completions]} picked={policy.completions === completions} many={false} disabled={pending} onPress={() => save({ ...policy, completions })} />
        ))}
      </View>
      <SaidLine said={said} />
    </View>
  )
}

/** The notification settings this device keeps on the server of `store`. They can change only once the server told them. */
export function NotificationPolicySettings({ store }: { store: AppStore }) {
  const online = useStore(store, (state) => state.connection === "online")
  const policy = useStore(store, (state) => state.notifications?.policy ?? null)
  const problem = useStore(store, (state) => state.notificationsProblem)
  const refresh = () => void store.getState().refreshNotifications(deviceTimeZone())

  useEffect(() => {
    if (online) void store.getState().refreshNotifications(deviceTimeZone())
  }, [online, store])

  if (policy !== null) return <PolicyForm store={store} policy={policy} />
  if (!online || problem === "unsupported") return null
  return (
    <View className="gap-2">
      <Text testID="notification-settings-state" className="text-sm text-muted-foreground">{settingsUnknown(problem)}</Text>
      {problem === "failed" && <SheetButton testID="notification-settings-retry" label={TRY_AGAIN} onPress={refresh} />}
    </View>
  )
}
