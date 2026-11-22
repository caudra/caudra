import { Text } from "react-native"

export type PillTone = "neutral" | "ok" | "warn" | "error"

const TONES: Record<PillTone, string> = {
  neutral: "bg-muted text-muted-foreground",
  ok: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  warn: "bg-amber-500/10 text-amber-700 dark:text-amber-300",
  error: "bg-destructive/10 text-destructive",
}

/** A short status beside a row's name, as the web's `StatusPill` shows it. */
export function Pill({ label, tone = "neutral", testID }: { label: string; tone?: PillTone; testID?: string }) {
  return <Text testID={testID} className={`rounded-md px-2 py-0.5 text-xs ${TONES[tone]}`}>{label}</Text>
}
