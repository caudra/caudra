import { useEffect, useState } from "react"
import { View } from "react-native"
import { cancelAnimation, Easing, useAnimatedStyle, useReducedMotion, useSharedValue, withRepeat, withTiming } from "react-native-reanimated"

import type { PillTone } from "@/lib/state-tone"
import { PROGRESS_FAILED, PROGRESS_PAUSED, progressLabel, type Progress, type ProgressState } from "@/terminal/signals"
import { MotionView } from "~/ui/motion"

const PROGRESS = "Progress"
const INDETERMINATE = 3
const SWEEP_MS = 1400
/** How much of the bar's width the sweep of a progress without a percent covers. */
const SWEEP_SHARE = 0.3
const FULL = 100
const FILLS: Record<ProgressState, string> = { 1: "bg-primary", 2: "bg-destructive", 3: "bg-primary", 4: "bg-muted-foreground" }

export function progressTone(progress: Progress): PillTone {
  return progress.state === PROGRESS_FAILED ? "error" : progress.state === PROGRESS_PAUSED ? "muted" : "busy"
}

/** A segment that crosses the bar again and again, or stands still across it under reduced motion. */
function Sweep({ fill }: { fill: string }) {
  const still = useReducedMotion()
  const [width, setWidth] = useState(0)
  const crossed = useSharedValue(0)
  useEffect(() => {
    if (still || width === 0) return
    crossed.value = withRepeat(withTiming(1, { duration: SWEEP_MS, easing: Easing.inOut(Easing.quad) }), -1)
    return () => cancelAnimation(crossed)
  }, [still, width, crossed])
  const moving = useAnimatedStyle(() => ({ transform: [{ translateX: (crossed.value * (1 + SWEEP_SHARE) - SWEEP_SHARE) * width }] }))
  return (
    <View className="h-full" onLayout={(event) => setWidth(event.nativeEvent.layout.width)}>
      {still ? <View className={`h-full opacity-50 ${fill}`} /> : <MotionView className={`h-full ${fill}`} style={[{ width: width * SWEEP_SHARE }, moving]} />}
    </View>
  )
}

/** The progress a terminal's program reports with `OSC 9 ; 4`, as a thin bar across the top of its screen. */
export function TerminalProgressBar({ progress }: { progress: Progress }) {
  const fill = FILLS[progress.state]
  return (
    <View
      testID="terminal-progress"
      pointerEvents="none"
      accessible
      accessibilityRole="progressbar"
      accessibilityLabel={`${PROGRESS} ${progressLabel(progress)}`}
      accessibilityValue={progress.percent === null ? undefined : { min: 0, max: FULL, now: progress.percent }}
      className="absolute inset-x-0 top-0 h-[3px] overflow-hidden bg-muted"
    >
      {progress.state === INDETERMINATE ? <Sweep fill={fill} /> : <View className={`h-full ${fill}`} style={{ width: `${progress.percent ?? FULL}%` }} />}
    </View>
  )
}
