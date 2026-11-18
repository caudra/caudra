import { useEffect, useState } from "react"
import { ActivityIndicator, Text, View } from "react-native"

import { formatElapsed } from "@/chat/clock"
import { lastTurn } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import { activityOf } from "@/status/activity"

const TICK_MS = 1000
const CLOCK_SEPARATOR = "· "

function Elapsed({ since }: { since: number }) {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), TICK_MS)
    return () => clearInterval(timer)
  }, [])
  return (
    <Text testID="activity-clock" className="text-xs text-muted-foreground">
      {CLOCK_SEPARATOR}
      {formatElapsed(Math.max(0, now - since))}
    </Text>
  )
}

/** One line over the composer: what the turn is doing and for how long, or that the session is ready. */
export function ActivityLine({ session }: { session: ChatSession }) {
  const activity = activityOf(session)
  const startedAt = session.turn === null ? null : (lastTurn(session.turns)?.startedAt ?? null)
  return (
    <View testID="activity" accessibilityRole="text" accessibilityLiveRegion="polite" className="min-h-6 flex-row items-center gap-2 px-4">
      {activity.kind === "working" || activity.kind === "stopping" ? (
        <ActivityIndicator size="small" colorClassName="accent-primary" />
      ) : (
        <View className={`size-2 rounded-full ${activity.kind === "waiting" ? "bg-destructive" : "bg-muted-foreground"}`} />
      )}
      <Text testID="activity-text" numberOfLines={1} className="min-w-0 shrink text-xs text-muted-foreground">
        {activity.text}
      </Text>
      {startedAt !== null && <Elapsed since={startedAt} />}
    </View>
  )
}
