import { Text, View } from "react-native"

import { PLAN_CHOICE_TEXTS } from "@/acp/controls"
import { useApp } from "@/store"
import { BottomSheet, SheetButton } from "~/asks/controls"

/** Asks how a prompt the session refused goes in while it would plan behind
 * Build work: back to the message box, queued next, or in place of that work.
 * Closing it any other way keeps on editing. */
export function PlanChoiceSheet({ sessionId }: { sessionId: string }) {
  const held = useApp((state) => (state.planChoices[sessionId]?.length ?? 0) > 0)
  const choosePlan = useApp((state) => state.choosePlan)
  const keepEditing = useApp((state) => state.keepEditing)
  const keep = () => keepEditing(sessionId)
  return (
    <BottomSheet testID="plan-choice" visible={held} onClose={keep}>
      <Text className="text-base font-semibold text-foreground">{PLAN_CHOICE_TEXTS.title}</Text>
      <View className="gap-1">
        {PLAN_CHOICE_TEXTS.body.map((line) => (
          <Text key={line} className="text-sm text-muted-foreground">
            {line}
          </Text>
        ))}
      </View>
      <View className="gap-2">
        <SheetButton testID="plan-keep-editing" label={PLAN_CHOICE_TEXTS.keepEditing} onPress={keep} />
        <SheetButton testID="plan-queue" label={PLAN_CHOICE_TEXTS.queue} tone="primary" onPress={() => choosePlan(sessionId, "queue")} />
        <SheetButton testID="plan-stop" label={PLAN_CHOICE_TEXTS.stop} tone="destructive" onPress={() => choosePlan(sessionId, "stop")} />
      </View>
    </BottomSheet>
  )
}
