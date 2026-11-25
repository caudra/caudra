import { Fragment, useState } from "react"
import { Pressable, Text, View, type LayoutChangeEvent } from "react-native"

import {
  hiddenSteps,
  planLabel,
  planSteps,
  planWindow,
  stackMarks,
  type HiddenSteps,
  type PlanLine as Line,
  type PlanMark,
  type PlanMetrics,
} from "@/sessions/organization"

/** How far past the line a tap still opens the plan, so the target is 44 points high. */
const HIT_SLOP = { top: 12, bottom: 12 }
/** The most dots a stack of hidden steps draws. */
const MAX_STACK_DOTS = 3
const DOT_PX = 8
const STACK_STEP_PX = 3
const METRICS: PlanMetrics = { dot: DOT_PX, link: 6, stack: DOT_PX + (MAX_STACK_DOTS - 1) * STACK_STEP_PX }
const STACK_OVERLAP = { marginLeft: STACK_STEP_PX - DOT_PX }
const DOT_CLASSES: Record<PlanMark, string> = {
  completed: "border-emerald-600 bg-emerald-600 dark:border-emerald-400 dark:bg-emerald-400",
  in_progress: "border-amber-600 dark:border-amber-400",
  pending: "border-muted-foreground opacity-70",
  cancelled: "border-muted-foreground bg-muted-foreground opacity-40",
  unknown: "border-muted-foreground opacity-70",
}
const LINK_DONE = "bg-emerald-600/60 dark:bg-emerald-400/60"
const LINK = "bg-border"

type Side = "before" | "after"

function Link({ done }: { done: boolean }) {
  return <View className={`h-px w-1.5 ${done ? LINK_DONE : LINK}`} />
}

function Stack({ hidden, side, testID }: { hidden: HiddenSteps; side: Side; testID: string }) {
  const marks = stackMarks(hidden, side, MAX_STACK_DOTS)
  const drawn = side === "before" ? marks.toReversed() : marks
  return (
    <View testID={`${testID}-stack-${side}`} className="flex-row items-center">
      {drawn.map((mark, index) => (
        <View
          key={index}
          className={`size-2 rounded-full border ${DOT_CLASSES[mark]}`}
          style={[index > 0 && STACK_OVERLAP, { zIndex: side === "before" ? index : drawn.length - index }]}
        />
      ))}
    </View>
  )
}

const widthOf = (event: LayoutChangeEvent) => event.nativeEvent.layout.width

/** A plan as a line of dots around the step in focus, as many as its width
 * holds, joined where the steps were done one after another. A stack at
 * either end stands for the steps that do not fit, and how many are done ends
 * the line. A tap opens it whole. */
export function PlanDots({ line, testID, onOpen }: { line: Line; testID: string; onOpen: () => void }) {
  const [width, setWidth] = useState(0)
  const [countWidth, setCountWidth] = useState(0)
  const range = planWindow(line, width - countWidth, METRICS)
  const before = hiddenSteps(line, range, "before")
  const after = hiddenSteps(line, range, "after")
  const done = (index: number) => line.steps[index]?.status === "completed"
  const shown = line.steps.slice(range.first, range.first + range.count)
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityLabel={planLabel(line)}
      hitSlop={HIT_SLOP}
      onPress={onOpen}
      onLayout={(event) => setWidth(widthOf(event))}
      className="flex-row items-center py-1"
    >
      {before && (
        <>
          <Stack hidden={before} side="before" testID={testID} />
          <Link done={done(range.first - 1)} />
        </>
      )}
      {shown.map((step, offset) => (
        <Fragment key={range.first + offset}>
          {offset > 0 && <Link done={done(range.first + offset - 1)} />}
          <View testID={`${testID}-${step.status}`} className={`size-2 rounded-full border ${DOT_CLASSES[step.status]}`} />
        </Fragment>
      ))}
      {after && (
        <>
          <Link done={done(range.first + range.count - 1)} />
          <Stack hidden={after} side="after" testID={testID} />
        </>
      )}
      <Text className="pl-2 text-xs text-muted-foreground tabular-nums" onLayout={(event) => setCountWidth(widthOf(event))}>
        {planSteps(line.done, line.total)}
      </Text>
    </Pressable>
  )
}
