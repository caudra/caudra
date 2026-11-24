import { Fragment } from "react"
import { Pressable, Text, View } from "react-native"

import type { TodoStatus } from "@/chat/todos/model"
import { planLabel, planSteps, type PlanLine as Line } from "@/sessions/organization"

/** How far past the line a tap still opens the plan, so the target is 44 points high. */
const HIT_SLOP = { top: 12, bottom: 12 }
const DOT_CLASSES: Record<TodoStatus, string> = {
  completed: "border-emerald-600 bg-emerald-600 dark:border-emerald-400 dark:bg-emerald-400",
  in_progress: "border-amber-600 dark:border-amber-400",
  pending: "border-muted-foreground opacity-70",
  cancelled: "border-muted-foreground bg-muted-foreground opacity-40",
}
const LINK_DONE = "bg-emerald-600/60 dark:bg-emerald-400/60"
const LINK = "bg-border"

/** A plan as a line of dots, one per step, joined where the steps were done
 * one after another, and how many are done at its end. A tap opens it whole. */
export function PlanDots({ line, testID, onOpen }: { line: Line; testID: string; onOpen: () => void }) {
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityLabel={planLabel(line)}
      hitSlop={HIT_SLOP}
      onPress={onOpen}
      className="flex-row items-center self-start py-1"
    >
      {line.before > 0 && <Text className="pr-1 text-xs text-muted-foreground">+{line.before}</Text>}
      {line.steps.map((step, index) => (
        <Fragment key={index}>
          {index > 0 && <View className={`h-px w-1.5 ${line.steps[index - 1]!.status === "completed" ? LINK_DONE : LINK}`} />}
          <View testID={`${testID}-${step.status}`} className={`size-2 rounded-full border ${DOT_CLASSES[step.status]}`} />
        </Fragment>
      ))}
      {line.after > 0 && <Text className="pl-1 text-xs text-muted-foreground">+{line.after}</Text>}
      <Text className="pl-2 text-xs text-muted-foreground tabular-nums">{planSteps(line.done, line.total)}</Text>
    </Pressable>
  )
}
