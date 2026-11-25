import { useContext, type ReactNode } from "react"
import { ActivityIndicator, Text, View } from "react-native"

import { RETRY_NOW_FEATURE, type RuntimeState } from "@/acp/controls"
import { lastTurn } from "@/chat/turns"
import type { ChatSession } from "@/chat/types"
import type { AgentMode } from "@/events/stream"
import { RETRY_NOW_LABEL, RETRYING_NOW_TEXT, retryWaitText } from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { sessionMode } from "@/sessions/organization"
import { activityOf } from "@/status/activity"
import { chatOpenFor, controlsOf, sessionFeatures, useApp } from "@/store"
import { SaidLine, SheetButton } from "~/asks/controls"
import { ActivityChip } from "~/chat/activity-sheet"
import { PrefillLine } from "~/chat/child-details"
import { Clock } from "~/chat/clock"
import { OpenSheet } from "~/chat/sheets"
import { icons } from "~/ui/icons"

const CLOCK_SEPARATOR = "· "
const SPINNER_TONES: Record<AgentMode, string> = {
  build: "accent-violet-600 dark:accent-violet-400",
  plan: "accent-pink-600 dark:accent-pink-400",
}

function RetryControl({ sessionId, retry }: { sessionId: string; retry: NonNullable<RuntimeState["retry"]> }) {
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const retryNow = useApp((state) => state.retryNow)
  const { pending, said, run } = useControl()
  return (
    <View className="gap-1 px-2">
      <View className="flex-row items-center gap-2">
        <Text accessibilityLiveRegion="polite" className="min-w-0 flex-1 text-xs text-muted-foreground">{retryWaitText(retry)}</Text>
        <SheetButton icon={icons.retry} label={RETRY_NOW_LABEL} disabled={!ready || pending} onPress={() => void run(async () => {
          await retryNow(sessionId)
          return RETRYING_NOW_TEXT
        })} />
      </View>
      <SaidLine said={said} />
    </View>
  )
}

export function RetryWait({ sessionId, children }: { sessionId: string; children?: ReactNode }) {
  const retry = useApp((state) => sessionFeatures(state, sessionId).includes(RETRY_NOW_FEATURE) ? controlsOf(state, sessionId).runtime.retry : null)
  return retry ? <RetryControl sessionId={sessionId} retry={retry} /> : children ?? null
}

/** One line over the composer: what the turn is doing and for how long, or
 * that the session is ready. While the model reads the prompt, how far it
 * has read stands in for what the turn is doing, unless the turn waits on
 * the reader. */
export function ActivityLine({ session }: { session: ChatSession }) {
  const activity = activityOf(session)
  const mode = useApp((state) => sessionMode(state, session.id))
  const open = useContext(OpenSheet)
  const { prefill } = session
  const startedAt = session.turn === null ? null : (lastTurn(session.turns)?.startedAt ?? null)
  return (
    <View className="flex-row items-center gap-2 pr-4">
      <View className="min-w-0 flex-1">
        <RetryWait sessionId={session.id}>
          <View testID="activity" className="min-h-6 flex-row items-center gap-2 pl-4">
            {activity.kind === "working" || activity.kind === "stopping" ? (
              <ActivityIndicator size="small" colorClassName={SPINNER_TONES[mode]} />
            ) : (
              <View className={`size-2 rounded-full ${activity.kind === "waiting" ? "bg-destructive" : "bg-muted-foreground"}`} />
            )}
            <View testID="activity-status" accessibilityRole="text" accessibilityLiveRegion="polite" className="min-w-0 shrink">
              {prefill.progress !== null && activity.kind !== "waiting" ? (
                <PrefillLine progress={prefill.progress} rate={prefill.rate.perSecond} />
              ) : (
                <Text testID="activity-text" numberOfLines={1} className="text-xs text-muted-foreground">
                  {activity.text}
                </Text>
              )}
            </View>
            {startedAt !== null && <Clock since={startedAt} prefix={CLOCK_SEPARATOR} testID="activity-clock" />}
          </View>
        </RetryWait>
      </View>
      <ActivityChip sessionId={session.id} open={open} />
    </View>
  )
}
