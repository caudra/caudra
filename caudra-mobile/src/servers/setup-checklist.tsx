import { Text, View } from "react-native"
import { useSyncExternalStore } from "react"
import type { ServerConnection } from "~/servers/connection"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

const STEPS = [
  { key: "reached", label: "Server reached", short: "Reached" },
  { key: "allowed", label: "Notifications allowed", short: "Allowed" },
  { key: "accepted", label: "Push service accepted the test", short: "Test accepted" },
] as const
const YES = "Yes"
const NOT_YET = "Not yet"
const NO_CONNECTION = () => () => {}

type Steps = Record<(typeof STEPS)[number]["key"], boolean>

export function useReached(connection: ServerConnection | null | undefined) {
  return useSyncExternalStore(connection?.store.subscribe ?? NO_CONNECTION, () => connection?.store.getState().connection === "online")
}

/** One mark per setup step, each read out with whether it is done yet. */
export function SetupChecklist(steps: Steps) {
  return (
    <View className="flex-row flex-wrap gap-x-4 gap-y-1">
      {STEPS.map(({ key, label, short }) => (
        <View key={key} accessible accessibilityLabel={`${label}: ${steps[key] ? YES : NOT_YET}`} className="flex-row items-center gap-1.5">
          <Icon icon={steps[key] ? icons.notice.success : icons.answer.notPicked} size="sm" className={steps[key] ? "text-emerald-700 dark:text-emerald-400" : "text-muted-foreground"} />
          <Text className="text-sm text-muted-foreground">{short}</Text>
        </View>
      ))}
    </View>
  )
}
