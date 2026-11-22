import { Text, View } from "react-native"

import { stateTone, type PillTone } from "@/lib/state-tone"

const TONES: Record<PillTone, string> = {
  muted: "text-muted-foreground",
  busy: "text-primary",
  ok: "text-emerald-700 dark:text-emerald-400",
  warn: "text-amber-700 dark:text-amber-400",
  error: "text-destructive",
}

export function StatusPill({ label, tone = stateTone(label), live, testID }: { label: string; tone?: PillTone; live?: boolean; testID?: string }) {
  return <View testID={testID} className="max-w-full flex-row items-center gap-1.5 self-start rounded-full bg-muted px-2 py-0.5">
    {live && <View className="size-2 rounded-full bg-emerald-500" />}
    <Text className={`shrink text-xs font-medium ${TONES[tone]}`}>{label}</Text>
  </View>
}
